//! Configuration loading, CLI parsing, and strict loopback bind validation.

use core::fmt;
use core::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4};

use fe_ulib::env;
use fe_ulib::fs;
use fe_ulib::prelude::*;
use fe_ulib::process;
use fe_util::args::Command;
use fe_util::config::Config;

/// Default configuration file path.
pub const DEFAULT_CONFIG_PATH: &str = "/etc/remoted.conf";
/// Default TCP port for RFB/VNC display `:0`.
pub const DEFAULT_PORT: u16 = 5900;
/// Hard ceiling on simultaneous RFB viewers.
pub const MAX_CLIENTS_LIMIT: usize = 4;
/// Default desktop name advertised in ServerInit.
pub const DEFAULT_DESKTOP_NAME: &str = "Ferrite";

/// Errors produced when loading or validating daemon configuration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConfigError {
    /// Non-loopback bind address refused because Security Type None is used.
    NonLoopbackBind {
        /// The address the user attempted to configure.
        address: String,
    },
    /// Invalid IP address or port syntax.
    InvalidAddress(String),
    /// Invalid numeric or boolean setting.
    InvalidValue {
        /// Key or flag name.
        field: &'static str,
        /// Offending value.
        value: String,
    },
    /// Configuration file read failure (only when an explicit path was given).
    ReadFailed {
        /// Path that failed to open or read.
        path: String,
        /// Human-readable error message.
        reason: String,
    },
    /// Command-line argument parse result (`--help`, `--version`, or usage error).
    Cli {
        /// Text to print to stdout or stderr.
        text: String,
        /// Exit code (`0` for help/version, `2` for usage error).
        exit_code: i32,
    },
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ConfigError::NonLoopbackBind { address } => write!(
                f,
                "remoted: refusing to bind to {address}: RFB security type None is allowed only on loopback 127.0.0.1 (connect through an SSH tunnel such as 'vncviewer -via user@pi localhost:0')"
            ),
            ConfigError::InvalidAddress(addr) => {
                write!(f, "remoted: invalid listen address '{addr}'")
            }
            ConfigError::InvalidValue { field, value } => {
                write!(f, "remoted: invalid value '{value}' for {field}")
            }
            ConfigError::ReadFailed { path, reason } => {
                write!(f, "remoted: cannot read config '{path}': {reason}")
            }
            ConfigError::Cli { text, .. } => f.write_str(text),
        }
    }
}

/// Validated runtime configuration for `remoted`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemotedConfig {
    /// Loopback IPv4 socket address to bind (`127.0.0.1:<port>`).
    pub listen_addr: SocketAddrV4,
    /// Disable all pointer, keyboard, and incoming clipboard injection.
    pub view_only: bool,
    /// Maximum simultaneous viewer connections (`1..=4`).
    pub max_clients: usize,
    /// Name sent in RFB `ServerInit`.
    pub desktop_name: String,
    /// `fe-display` socket name (empty uses `fe_display::socket_name()`).
    pub display_socket: Option<String>,
    /// UID of the graphical session owner allowed alongside root (uid 0).
    ///
    /// When `remoted` runs as a regular user, this defaults to `process::getuid()`.
    /// When launched as root (uid 0, e.g. from a system service), it checks
    /// `FERRITE_SESSION_UID` and `SUDO_UID`, otherwise defaulting to `0` (root-only,
    /// fail-closed) until configured via `session_uid` in `/etc/remoted.conf` or
    /// `--session-uid`.
    pub session_uid: u32,
}

fn resolve_default_session_uid(
    effective_uid: u32,
    ferrite_session_uid: Option<&str>,
    sudo_uid: Option<&str>,
) -> u32 {
    if effective_uid != 0 {
        return effective_uid;
    }
    for candidate in [ferrite_session_uid, sudo_uid].into_iter().flatten() {
        if let Ok(uid) = candidate.trim().parse::<u32>()
            && uid != 0
        {
            return uid;
        }
    }
    0
}

fn default_session_uid() -> u32 {
    let uid = process::getuid();
    if uid != 0 {
        return uid;
    }
    let ferrite_uid = env::var("FERRITE_SESSION_UID").ok();
    let sudo_uid = env::var("SUDO_UID").ok();
    resolve_default_session_uid(uid, ferrite_uid.as_deref(), sudo_uid.as_deref())
}

impl Default for RemotedConfig {
    fn default() -> Self {
        Self {
            listen_addr: SocketAddrV4::new(Ipv4Addr::LOCALHOST, DEFAULT_PORT),
            view_only: false,
            max_clients: MAX_CLIENTS_LIMIT,
            desktop_name: DEFAULT_DESKTOP_NAME.to_owned(),
            display_socket: None,
            session_uid: default_session_uid(),
        }
    }
}

/// Validate that a bind IP is strictly IPv4 loopback `127.0.0.1`.
///
/// Security Type None is never permitted on any non-loopback interface.
pub fn validate_loopback_ip(ip: IpAddr) -> Result<Ipv4Addr, ConfigError> {
    match ip {
        IpAddr::V4(v4) if v4 == Ipv4Addr::LOCALHOST => Ok(v4),
        other => Err(ConfigError::NonLoopbackBind {
            address: other.to_string(),
        }),
    }
}

/// Parse an address string (`"127.0.0.1"`, `"127.0.0.1:5900"`, or `"localhost:5901"`)
/// and verify it resolves strictly to `127.0.0.1`.
pub fn parse_and_validate_bind(
    addr_str: &str,
    default_port: u16,
) -> Result<SocketAddrV4, ConfigError> {
    let trimmed = addr_str.trim();
    if trimmed.is_empty() {
        return Err(ConfigError::InvalidAddress(addr_str.to_owned()));
    }
    if let Ok(sock) = trimmed.parse::<SocketAddr>() {
        let ip = validate_loopback_ip(sock.ip())?;
        return Ok(SocketAddrV4::new(ip, sock.port()));
    }
    if let Ok(ip) = trimmed.parse::<IpAddr>() {
        let ip = validate_loopback_ip(ip)?;
        return Ok(SocketAddrV4::new(ip, default_port));
    }
    // Support explicit "localhost" or "localhost:PORT" as canonical loopback alias.
    if trimmed.eq_ignore_ascii_case("localhost") {
        return Ok(SocketAddrV4::new(Ipv4Addr::LOCALHOST, default_port));
    }
    if let Some((host, port_str)) = trimmed.rsplit_once(':') {
        let port = port_str
            .parse::<u16>()
            .map_err(|_| ConfigError::InvalidAddress(addr_str.to_owned()))?;
        if host.eq_ignore_ascii_case("localhost") {
            return Ok(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port));
        }
        if let Ok(ip) = host.parse::<IpAddr>() {
            let v4 = validate_loopback_ip(ip)?;
            return Ok(SocketAddrV4::new(v4, port));
        }
        return Err(ConfigError::NonLoopbackBind {
            address: trimmed.to_owned(),
        });
    }
    // Any other hostname or address is not guaranteed to be 127.0.0.1.
    Err(ConfigError::NonLoopbackBind {
        address: trimmed.to_owned(),
    })
}

/// Apply key-value settings from `/etc/remoted.conf` text onto `cfg`.
pub fn apply_config_text(cfg: &mut RemotedConfig, text: &str) -> Result<(), ConfigError> {
    let parsed = Config::parse(text);

    let mut port = cfg.listen_addr.port();
    if let Some(port_raw) = parsed.get("port") {
        port = port_raw
            .parse::<u16>()
            .map_err(|_| ConfigError::InvalidValue {
                field: "port",
                value: port_raw.to_owned(),
            })?;
    }

    let addr_entry = parsed.get("listen").or_else(|| parsed.get("address"));
    if let Some(addr_raw) = addr_entry {
        cfg.listen_addr = parse_and_validate_bind(addr_raw, port)?;
        // If port was specified separately and address did not contain an explicit port,
        // `parse_and_validate_bind` already applied `port`. If both `listen = ip:p1` and
        // `port = p2` appear, the explicit `port` key overrides only if `address` had no `:`.
    } else {
        cfg.listen_addr.set_port(port);
    }

    if let Some(vo_key) = parsed.get("view_only").or_else(|| parsed.get("view-only")) {
        let vo = parsed
            .get_bool("view_only")
            .or_else(|| parsed.get_bool("view-only"))
            .ok_or_else(|| ConfigError::InvalidValue {
                field: "view_only",
                value: vo_key.to_owned(),
            })?;
        cfg.view_only = vo;
    }

    if let Some(mc_raw) = parsed
        .get("max_clients")
        .or_else(|| parsed.get("max-clients"))
    {
        let n = mc_raw
            .parse::<usize>()
            .map_err(|_| ConfigError::InvalidValue {
                field: "max_clients",
                value: mc_raw.to_owned(),
            })?;
        if n == 0 || n > MAX_CLIENTS_LIMIT {
            return Err(ConfigError::InvalidValue {
                field: "max_clients",
                value: mc_raw.to_owned(),
            });
        }
        cfg.max_clients = n;
    }

    if let Some(name) = parsed
        .get("desktop_name")
        .or_else(|| parsed.get("name"))
        .filter(|s| !s.is_empty())
    {
        cfg.desktop_name = name.to_owned();
    }

    if let Some(display) = parsed
        .get("display_socket")
        .or_else(|| parsed.get("display-socket"))
        .or_else(|| parsed.get("display"))
        .filter(|s| !s.is_empty())
    {
        cfg.display_socket = Some(display.to_owned());
    }

    if let Some(uid_raw) = parsed
        .get("session_uid")
        .or_else(|| parsed.get("session-uid"))
    {
        let uid = uid_raw
            .parse::<u32>()
            .map_err(|_| ConfigError::InvalidValue {
                field: "session_uid",
                value: uid_raw.to_owned(),
            })?;
        cfg.session_uid = uid;
    }

    Ok(())
}

/// Build the CLI argument parser definition.
pub fn cli_command() -> Command {
    Command::new("remoted")
        .about("RFB (VNC) remote desktop server for Ferrite OS")
        .version("0.1.0")
        .option(
            'c',
            "config",
            "PATH",
            "Configuration file path (default /etc/remoted.conf)",
        )
        .option(
            'l',
            "listen",
            "ADDR",
            "Listen address, must be 127.0.0.1[:PORT]",
        )
        .option('p', "port", "PORT", "TCP listen port (default 5900)")
        .flag(
            None,
            "view-only",
            "Disable pointer, key, and clipboard input",
        )
        .option(
            None,
            "max-clients",
            "N",
            "Maximum simultaneous viewers (1..=4)",
        )
        .option(None, "display", "NAME", "Display socket name")
        .option(
            None,
            "display-socket",
            "NAME",
            "Display socket name (alias for --display)",
        )
        .option(None, "name", "TITLE", "Desktop name advertised to viewers")
        .option(
            None,
            "session-uid",
            "UID",
            "Session owner UID allowed alongside root",
        )
}

/// Parse CLI arguments and load `/etc/remoted.conf` (or `--config`).
pub fn load_config<S: AsRef<str>>(args: &[S]) -> Result<RemotedConfig, ConfigError> {
    let cmd = cli_command();
    let matches = cmd.parse(args).map_err(|e| ConfigError::Cli {
        exit_code: e.exit_code(),
        text: e.to_string(),
    })?;

    let mut cfg = RemotedConfig::default();

    let (config_path, explicit_config) = match matches.value("config") {
        Some(p) => (p, true),
        None => (DEFAULT_CONFIG_PATH, false),
    };

    match fs::read_to_string(config_path) {
        Ok(text) => apply_config_text(&mut cfg, &text)?,
        Err(e) if !explicit_config && e == fe_ulib::Errno::ENOENT => {}
        Err(e) => {
            return Err(ConfigError::ReadFailed {
                path: config_path.to_owned(),
                reason: e.to_string(),
            });
        }
    }

    let mut port = cfg.listen_addr.port();
    if let Some(p_str) = matches.value("port") {
        port = p_str
            .parse::<u16>()
            .map_err(|_| ConfigError::InvalidValue {
                field: "--port",
                value: p_str.to_owned(),
            })?;
        cfg.listen_addr.set_port(port);
    }

    if let Some(listen_str) = matches.value("listen") {
        cfg.listen_addr = parse_and_validate_bind(listen_str, port)?;
    }

    if matches.flag("view-only") {
        cfg.view_only = true;
    }

    if let Some(mc_str) = matches.value("max-clients") {
        let n = mc_str
            .parse::<usize>()
            .map_err(|_| ConfigError::InvalidValue {
                field: "--max-clients",
                value: mc_str.to_owned(),
            })?;
        if n == 0 || n > MAX_CLIENTS_LIMIT {
            return Err(ConfigError::InvalidValue {
                field: "--max-clients",
                value: mc_str.to_owned(),
            });
        }
        cfg.max_clients = n;
    }

    if let Some(display) = matches
        .value("display-socket")
        .or_else(|| matches.value("display"))
    {
        cfg.display_socket = Some(display.to_owned());
    }

    if let Some(name) = matches.value("name") {
        cfg.desktop_name = name.to_owned();
    }

    if let Some(uid_str) = matches.value("session-uid") {
        let uid = uid_str
            .parse::<u32>()
            .map_err(|_| ConfigError::InvalidValue {
                field: "--session-uid",
                value: uid_str.to_owned(),
            })?;
        cfg.session_uid = uid;
    }

    // Final invariant check.
    validate_loopback_ip(IpAddr::V4(*cfg.listen_addr.ip()))?;
    Ok(cfg)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_non_loopback_addresses() {
        for bad in [
            "0.0.0.0",
            "0.0.0.0:5900",
            "192.168.1.10",
            "192.168.1.10:5900",
            "10.0.0.1:5901",
            "127.0.0.2:5900",
            "[::]:5900",
            "[::1]:5900",
            "example.com:5900",
        ] {
            let err = parse_and_validate_bind(bad, 5900).unwrap_err();
            let msg = err.to_string();
            assert!(
                matches!(err, ConfigError::NonLoopbackBind { .. }),
                "expected NonLoopbackBind for {bad}, got {err:?}"
            );
            assert!(
                msg.contains("127.0.0.1"),
                "clear explanation missing: {msg}"
            );
        }
    }

    #[test]
    fn accepts_loopback_variants() {
        assert_eq!(
            parse_and_validate_bind("127.0.0.1", 5900).unwrap(),
            SocketAddrV4::new(Ipv4Addr::LOCALHOST, 5900)
        );
        assert_eq!(
            parse_and_validate_bind("127.0.0.1:5905", 5900).unwrap(),
            SocketAddrV4::new(Ipv4Addr::LOCALHOST, 5905)
        );
        assert_eq!(
            parse_and_validate_bind("localhost:5902", 5900).unwrap(),
            SocketAddrV4::new(Ipv4Addr::LOCALHOST, 5902)
        );
    }

    #[test]
    fn parses_config_file_options() {
        let mut cfg = RemotedConfig::default();
        apply_config_text(
            &mut cfg,
            "address = 127.0.0.1\nport = 5907\nview_only = yes\nmax_clients = 2\nname = Pi4\n",
        )
        .unwrap();
        assert_eq!(
            cfg.listen_addr,
            SocketAddrV4::new(Ipv4Addr::LOCALHOST, 5907)
        );
        assert!(cfg.view_only);
        assert_eq!(cfg.max_clients, 2);
        assert_eq!(cfg.desktop_name, "Pi4");
    }

    #[test]
    fn rejects_max_clients_over_limit() {
        let mut cfg = RemotedConfig::default();
        assert!(apply_config_text(&mut cfg, "max_clients = 5\n").is_err());
        assert!(apply_config_text(&mut cfg, "max_clients = 0\n").is_err());
    }

    #[test]
    fn accepts_both_display_and_display_socket_keys_and_flags() {
        let mut cfg1 = RemotedConfig::default();
        apply_config_text(&mut cfg1, "display = disp-a\n").unwrap();
        assert_eq!(cfg1.display_socket.as_deref(), Some("disp-a"));

        let mut cfg2 = RemotedConfig::default();
        apply_config_text(&mut cfg2, "display_socket = disp-b\n").unwrap();
        assert_eq!(cfg2.display_socket.as_deref(), Some("disp-b"));

        let cli1 = load_config(&["--display", "sock-1"]).unwrap();
        assert_eq!(cli1.display_socket.as_deref(), Some("sock-1"));

        let cli2 = load_config(&["--display-socket", "sock-2"]).unwrap();
        assert_eq!(cli2.display_socket.as_deref(), Some("sock-2"));
    }

    #[test]
    fn resolves_default_session_uid_cleanly_for_user_and_root_launch() {
        assert_eq!(
            resolve_default_session_uid(1000, Some("2000"), Some("3000")),
            1000
        );
        assert_eq!(
            resolve_default_session_uid(0, Some("1001"), Some("1002")),
            1001
        );
        assert_eq!(resolve_default_session_uid(0, None, Some("1002")), 1002);
        assert_eq!(resolve_default_session_uid(0, Some("invalid"), None), 0);
        assert_eq!(resolve_default_session_uid(0, None, None), 0);
    }
}
