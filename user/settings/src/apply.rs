//! Privileged helper mode (`settings --apply KEY VALUE`).
//!
//! Invoked via `sudo settings --apply KEY VALUE` for system-wide configuration
//! changes. Re-validates every key and value independently before touching any
//! system file or kernel syscall, and writes configuration files atomically.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::fmt;
use core::time::Duration;
use fe_display::keyboard::Layout;
use fe_ulib::Errno;
use fe_ulib::fs;
use fe_ulib::time::SystemTime;
use fe_users::{Database, NewUser, Removal, UserChange};
use fe_util::config::Config;

use crate::config::{valid_secret_bytes, write_atomic_text, write_atomic_text_mode, zero_vec};

/// Maximum configuration file size read by the privileged helper (256 KiB).
const MAX_CONFIG_BYTES: u64 = 256 * 1024;
use crate::system::{
    INIT_SOCKET, init_control_request, parse_datetime_utc, validate_hostname,
    validate_service_name, validate_static_network, validate_timezone,
};

/// A validated request for `settings --apply KEY VALUE`.
#[derive(Debug, PartialEq, Eq)]
pub struct ApplyRequest {
    pub key: String,
    pub value: String,
    /// Optional secret payload passed over stdin (never on the CLI command line).
    pub secret: Option<Vec<u8>>,
    /// Filesystem root (`"/"` in production; sandbox dir in unit tests).
    pub root: String,
    /// Init control socket name.
    pub init_socket: String,
}

impl ApplyRequest {
    /// Creates a production request rooted at `"/"`.
    pub fn new(key: impl Into<String>, value: impl Into<String>) -> ApplyRequest {
        ApplyRequest {
            key: key.into(),
            value: value.into(),
            secret: None,
            root: String::from("/"),
            init_socket: String::from(INIT_SOCKET),
        }
    }

    /// Sets a custom sandbox root for isolated testing.
    pub fn with_root(mut self, root: impl Into<String>) -> ApplyRequest {
        self.root = root.into();
        self
    }

    /// Attaches a secret password buffer (read from stdin by the CLI helper).
    pub fn with_secret(mut self, secret: Vec<u8>) -> ApplyRequest {
        self.secret = Some(secret);
        self
    }

    fn resolve(&self, abs: &str) -> String {
        if self.root == "/" || self.root.is_empty() {
            String::from(abs)
        } else {
            fe_ulib::path::join(&self.root, abs.trim_start_matches('/'))
        }
    }
}

impl Drop for ApplyRequest {
    fn drop(&mut self) {
        if let Some(sec) = &mut self.secret {
            zero_vec(sec);
        }
    }
}

/// Error returned by [`run_apply`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApplyError {
    pub message: String,
}

impl ApplyError {
    fn new(msg: impl Into<String>) -> ApplyError {
        ApplyError {
            message: msg.into(),
        }
    }
}

impl fmt::Display for ApplyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

/// Executes one privileged setting update, re-validating every parameter first.
pub fn run_apply(req: &ApplyRequest) -> Result<String, ApplyError> {
    let key = req.key.trim();
    let val = req.value.trim();

    match key {
        "hostname" => apply_hostname(req, val),
        "network.auto" => apply_network_auto(req),
        "network.static" => apply_network_static(req, val),
        "sshd.password_auth" => apply_sshd_password_auth(req, val),
        "sshd.port" => apply_sshd_port(req, val),
        "remoted.port" => apply_remoted_port(req, val),
        "timezone" => apply_timezone(req, val),
        "ntp.enabled" => apply_ntp_enabled(req, val),
        "datetime" => apply_datetime(req, val),
        "keyboard.layout" => apply_keyboard_layout(req, val),
        "service.start" => apply_service_action(req, "start", val),
        "service.stop" => apply_service_action(req, "stop", val),
        "service.restart" => apply_service_action(req, "restart", val),
        "user.add" => apply_user_add(req, val),
        "user.remove" => apply_user_remove(req, val),
        "user.admin" => apply_user_admin(req, val),
        "user.fullname" => apply_user_fullname(req, val),
        "user.passwd" => apply_user_passwd(req, val),
        other => Err(ApplyError::new(format!(
            "Unsupported setting key '{other}'."
        ))),
    }
}

fn apply_hostname(req: &ApplyRequest, val: &str) -> Result<String, ApplyError> {
    validate_hostname(val).map_err(ApplyError::new)?;
    update_config_file(&req.resolve("/etc/ferrite.conf"), |cfg| {
        cfg.set("hostname", val)
            .map_err(|e| format!("Invalid hostname config value: {e}"))
    })?;
    if req.root == "/" {
        let _ = fe_ulib::sys::set_hostname(val);
    }
    Ok(format!("Computer name set to '{val}'."))
}

fn apply_network_auto(req: &ApplyRequest) -> Result<String, ApplyError> {
    update_config_file(&req.resolve("/etc/ferrite.conf"), |cfg| {
        cfg.set_in("network", "mode", "auto")
            .map_err(|e| format!("{e}"))?;
        cfg.remove_in("network", "dhcp");
        cfg.remove_in("network", "address");
        cfg.remove_in("network", "ip");
        cfg.remove_in("network", "prefix");
        cfg.remove_in("network", "gateway");
        cfg.remove_in("network", "dns");
        Ok(())
    })?;
    Ok(String::from("Network set to automatic (DHCP)."))
}

/// Value format: `ip/prefix|gateway|dns1,dns2`
fn apply_network_static(req: &ApplyRequest, val: &str) -> Result<String, ApplyError> {
    let parts: Vec<&str> = val.split('|').collect();
    if parts.len() != 3 {
        return Err(ApplyError::new(
            "Static network value must be 'ip/prefix|gateway|dns'.",
        ));
    }
    let Some((ip_raw, pfx_raw)) = parts[0].split_once('/') else {
        return Err(ApplyError::new("Static address must include '/prefix'."));
    };
    let (ip, pfx, gw, dns) =
        validate_static_network(ip_raw, pfx_raw, parts[1], parts[2]).map_err(ApplyError::new)?;
    let cidr = format!("{ip}/{pfx}");
    let dns_joined = dns.join(", ");

    update_config_file(&req.resolve("/etc/ferrite.conf"), |cfg| {
        cfg.set_in("network", "mode", "static")
            .map_err(|e| format!("{e}"))?;
        cfg.remove_in("network", "dhcp");
        cfg.remove_in("network", "ip");
        cfg.remove_in("network", "prefix");
        cfg.set_in("network", "address", &cidr)
            .map_err(|e| format!("{e}"))?;
        if gw.is_empty() {
            cfg.remove_in("network", "gateway");
        } else {
            cfg.set_in("network", "gateway", &gw)
                .map_err(|e| format!("{e}"))?;
        }
        if dns_joined.is_empty() {
            cfg.remove_in("network", "dns");
        } else {
            cfg.set_in("network", "dns", &dns_joined)
                .map_err(|e| format!("{e}"))?;
        }
        Ok(())
    })?;
    Ok(format!("Fixed network address saved ({cidr})."))
}

fn apply_sshd_password_auth(req: &ApplyRequest, val: &str) -> Result<String, ApplyError> {
    let enabled = parse_strict_bool(val)?;
    let sshd_path = req.resolve("/etc/sshd.conf");
    let existing = read_regular_config_or_missing(&sshd_path)?;
    let parsed = Config::parse(&existing);
    let pubkey_enabled = parsed.bool_or("publickey_auth", true);
    if !enabled && !pubkey_enabled {
        return Err(ApplyError::new(
            "Cannot disable password login while public key login is also disabled.",
        ));
    }
    update_config_file(&sshd_path, |cfg| {
        cfg.set("password_auth", if enabled { "true" } else { "false" })
            .map_err(|e| format!("{e}"))
    })?;
    Ok(if enabled {
        String::from("SSH password login enabled.")
    } else {
        String::from("SSH password login disabled (keys only).")
    })
}

fn apply_sshd_port(req: &ApplyRequest, val: &str) -> Result<String, ApplyError> {
    let port: u16 = val
        .parse()
        .map_err(|_| ApplyError::new("SSH port must be a number from 1 to 65535."))?;
    if port == 0 {
        return Err(ApplyError::new("SSH port must be between 1 and 65535."));
    }
    let port_str = port.to_string();
    update_config_file(&req.resolve("/etc/sshd.conf"), |cfg| {
        cfg.set("port", &port_str).map_err(|e| format!("{e}"))
    })?;
    Ok(format!("SSH port set to {port}."))
}

fn apply_remoted_port(req: &ApplyRequest, val: &str) -> Result<String, ApplyError> {
    let port: u16 = val
        .parse()
        .map_err(|_| ApplyError::new("Remote desktop port must be between 5900 and 65535."))?;
    if port < 5900 {
        return Err(ApplyError::new(
            "Remote desktop port must be 5900 or higher.",
        ));
    }
    let port_str = port.to_string();
    update_config_file(&req.resolve("/etc/remoted.conf"), |cfg| {
        cfg.set("port", &port_str).map_err(|e| format!("{e}"))
    })?;
    Ok(format!("Remote desktop port set to {port}."))
}

fn apply_timezone(req: &ApplyRequest, val: &str) -> Result<String, ApplyError> {
    let tz = validate_timezone(val).map_err(ApplyError::new)?;
    let tz_path = req.resolve("/etc/timezone");
    ensure_regular_or_missing(&tz_path)?;
    write_atomic_text_mode(&tz_path, &format!("{tz}\n"), 0o644).map_err(ApplyError::new)?;
    update_config_file(&req.resolve("/etc/ferrite.conf"), |cfg| {
        cfg.set("timezone", &tz).map_err(|e| format!("{e}"))
    })?;
    Ok(format!("Time zone set to {tz}."))
}

fn apply_ntp_enabled(req: &ApplyRequest, val: &str) -> Result<String, ApplyError> {
    let enabled = parse_strict_bool(val)?;
    update_config_file(&req.resolve("/etc/ferrite.conf"), |cfg| {
        cfg.set_in("ntp", "enabled", if enabled { "true" } else { "false" })
            .map_err(|e| format!("{e}"))
    })?;
    Ok(if enabled {
        String::from("Automatic network time enabled.")
    } else {
        String::from("Automatic network time disabled.")
    })
}

fn apply_datetime(req: &ApplyRequest, val: &str) -> Result<String, ApplyError> {
    let secs = parse_datetime_utc(val).map_err(ApplyError::new)?;
    if req.root == "/" {
        let target = SystemTime::UNIX_EPOCH
            .checked_add(Duration::from_secs(secs))
            .ok_or_else(|| ApplyError::new("Date value out of range."))?;
        SystemTime::set(target)
            .map_err(|e| ApplyError::new(format!("Could not set system clock ({e}).")))?;
    } else {
        write_atomic_text(
            &req.resolve("/var/lib/last-manual-clock"),
            &format!("{secs}\n"),
        )
        .map_err(ApplyError::new)?;
    }
    Ok(format!("System clock updated to {val} UTC."))
}

fn apply_keyboard_layout(req: &ApplyRequest, val: &str) -> Result<String, ApplyError> {
    let Some(layout) = Layout::from_name(val) else {
        return Err(ApplyError::new(format!("Unknown keyboard layout '{val}'.")));
    };
    update_config_file(&req.resolve("/etc/ferrite.conf"), |cfg| {
        cfg.set("keyboard", layout.name())
            .map_err(|e| format!("{e}"))
    })?;
    Ok(format!("System keyboard layout set to {}.", layout.title()))
}

fn apply_service_action(req: &ApplyRequest, action: &str, val: &str) -> Result<String, ApplyError> {
    let svc = validate_service_name(val).map_err(ApplyError::new)?;
    init_control_request(
        &req.init_socket,
        &format!("{action} {svc}"),
        Duration::from_secs(15),
    )
    .map_err(ApplyError::new)?;
    Ok(format!("Service '{svc}': {action} succeeded."))
}

/// Value format: `username|admin(true/false)|full_name` with password via `req.secret`.
fn apply_user_add(req: &ApplyRequest, val: &str) -> Result<String, ApplyError> {
    let parts: Vec<&str> = val.splitn(3, '|').collect();
    if parts.len() != 3 {
        return Err(ApplyError::new(
            "User specification must be 'username|admin|fullname'.",
        ));
    }
    let name = parts[0].trim();
    if !fe_users::valid_name(name) {
        return Err(ApplyError::new(format!(
            "'{name}' is not a valid user name."
        )));
    }
    let admin = parse_strict_bool(parts[1].trim())?;
    let full_name = parts[2].trim();
    if !fe_users::valid_full_name(full_name) {
        return Err(ApplyError::new(
            "Full name contains invalid characters (colons or control characters).",
        ));
    }
    let secret = req
        .secret
        .as_deref()
        .filter(|b| !b.is_empty())
        .ok_or_else(|| ApplyError::new("A non-empty password is required for a new user."))?;
    if secret.len() < 4 {
        return Err(ApplyError::new(
            "Password must be at least 4 characters long.",
        ));
    }
    if !valid_secret_bytes(secret) {
        return Err(ApplyError::new(
            "Password cannot contain line breaks or NUL bytes.",
        ));
    }

    let db = Database::at(&req.root);
    let mut new_user = NewUser::new(name);
    new_user.full_name = full_name;
    new_user.admin = admin;
    new_user.password = Some(secret);
    db.add_user(&new_user)
        .map_err(|e| ApplyError::new(format!("Could not add user '{name}': {e}")))?;
    Ok(format!("Created user account '{name}'."))
}

fn apply_user_remove(req: &ApplyRequest, val: &str) -> Result<String, ApplyError> {
    let name = val.trim();
    if name == "root" || !fe_users::valid_name(name) {
        return Err(ApplyError::new(format!(
            "Account '{name}' cannot be removed."
        )));
    }
    let db = Database::at(&req.root);
    let users = db
        .users()
        .map_err(|e| ApplyError::new(format!("Could not read users: {e}")))?;
    if let Some(target) = users.iter().find(|u| u.name == name)
        && db.is_admin(target).unwrap_or(false)
    {
        let other_admins = users
            .iter()
            .filter(|u| u.uid >= 1000 && u.name != name && db.is_admin(u).unwrap_or(false))
            .count();
        if other_admins == 0 {
            return Err(ApplyError::new(
                "Cannot remove the only administrator account.",
            ));
        }
    }
    db.remove_user(
        name,
        Removal {
            home: false,
            force: false,
        },
    )
    .map_err(|e| ApplyError::new(format!("Could not remove user '{name}': {e}")))?;
    Ok(format!("Removed user account '{name}'."))
}

/// Value format: `username|true|false`
fn apply_user_admin(req: &ApplyRequest, val: &str) -> Result<String, ApplyError> {
    let Some((name, flag)) = val.split_once('|') else {
        return Err(ApplyError::new(
            "Admin update must be 'username|true' or 'username|false'.",
        ));
    };
    let name = name.trim();
    if name == "root" || !fe_users::valid_name(name) {
        return Err(ApplyError::new(
            "Cannot change administrator status of that user.",
        ));
    }
    let make_admin = parse_strict_bool(flag.trim())?;
    let db = Database::at(&req.root);
    if !make_admin {
        // Refuse removing admin right from the last non-root administrator.
        let users = db
            .users()
            .map_err(|e| ApplyError::new(format!("Could not read users: {e}")))?;
        let other_admins = users
            .iter()
            .filter(|u| u.uid >= 1000 && u.name != name && db.is_admin(u).unwrap_or(false))
            .count();
        if other_admins == 0 {
            return Err(ApplyError::new(
                "Cannot remove administrator rights from the only administrator account.",
            ));
        }
    }
    let change = if make_admin {
        UserChange {
            add_groups: &["admin"],
            ..UserChange::default()
        }
    } else {
        UserChange {
            remove_groups: &["admin"],
            ..UserChange::default()
        }
    };
    db.update_user(name, &change)
        .map_err(|e| ApplyError::new(format!("Could not update '{name}': {e}")))?;
    Ok(if make_admin {
        format!("Granted administrator rights to '{name}'.")
    } else {
        format!("Removed administrator rights from '{name}'.")
    })
}

/// Value format: `username|Full Name`
fn apply_user_fullname(req: &ApplyRequest, val: &str) -> Result<String, ApplyError> {
    let Some((name, full)) = val.split_once('|') else {
        return Err(ApplyError::new(
            "Full name update must be 'username|Full Name'.",
        ));
    };
    let name = name.trim();
    let full = full.trim();
    if !fe_users::valid_name(name) {
        return Err(ApplyError::new(format!(
            "'{name}' is not a valid user name."
        )));
    }
    if !fe_users::valid_full_name(full) {
        return Err(ApplyError::new("Full name contains invalid characters."));
    }
    let db = Database::at(&req.root);
    let change = UserChange {
        full_name: Some(full),
        ..UserChange::default()
    };
    db.update_user(name, &change)
        .map_err(|e| ApplyError::new(format!("Could not update full name: {e}")))?;
    Ok(format!("Updated full name for '{name}'."))
}

fn apply_user_passwd(req: &ApplyRequest, val: &str) -> Result<String, ApplyError> {
    let name = val.trim();
    if !fe_users::valid_name(name) {
        return Err(ApplyError::new(format!(
            "'{name}' is not a valid user name."
        )));
    }
    let secret = req
        .secret
        .as_deref()
        .filter(|b| b.len() >= 4)
        .ok_or_else(|| ApplyError::new("New password must be at least 4 characters long."))?;
    if !valid_secret_bytes(secret) {
        return Err(ApplyError::new(
            "New password cannot contain line breaks or NUL bytes.",
        ));
    }
    let db = Database::at(&req.root);
    db.set_password(name, secret)
        .map_err(|e| ApplyError::new(format!("Could not change password for '{name}': {e}")))?;
    Ok(format!("Password changed for '{name}'."))
}

fn parse_strict_bool(val: &str) -> Result<bool, ApplyError> {
    match val {
        "true" | "1" | "yes" | "on" => Ok(true),
        "false" | "0" | "no" | "off" => Ok(false),
        other => Err(ApplyError::new(format!(
            "Expected true or false, got '{other}'."
        ))),
    }
}

fn ensure_regular_or_missing(file_path: &str) -> Result<bool, ApplyError> {
    match fs::symlink_metadata(file_path) {
        Ok(meta) => {
            if meta.is_symlink() {
                return Err(ApplyError::new(format!(
                    "Refusing to modify symbolic link '{file_path}'."
                )));
            }
            if !meta.is_file() {
                return Err(ApplyError::new(format!(
                    "Refusing to modify non-regular file '{file_path}'."
                )));
            }
            if meta.len() > MAX_CONFIG_BYTES {
                return Err(ApplyError::new(format!(
                    "Configuration file '{file_path}' exceeds 256 KiB limit."
                )));
            }
            Ok(true)
        }
        Err(Errno::ENOENT) => Ok(false),
        Err(e) => Err(ApplyError::new(format!(
            "Could not inspect '{file_path}': {e}"
        ))),
    }
}

fn read_regular_config_or_missing(file_path: &str) -> Result<String, ApplyError> {
    if !ensure_regular_or_missing(file_path)? {
        return Ok(String::new());
    }
    fs::read_to_string(file_path).map_err(|e| {
        ApplyError::new(format!(
            "Could not read existing configuration '{file_path}': {e}"
        ))
    })
}

fn update_config_file(
    file_path: &str,
    mutate: impl FnOnce(&mut Config) -> Result<(), String>,
) -> Result<(), ApplyError> {
    let existing = read_regular_config_or_missing(file_path)?;
    let mut cfg = Config::parse(&existing);
    mutate(&mut cfg).map_err(ApplyError::new)?;
    let rendered = cfg.to_string();
    write_atomic_text_mode(file_path, &rendered, 0o644).map_err(ApplyError::new)
}
