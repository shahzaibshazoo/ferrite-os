//! `cargo xtask update`: remote SFTP + sudo `/boot` update with rollback backup.
//!
//! Owned by Track 15 after `iface-xtask`.

use std::path::PathBuf;

use fe_util::args::Command;

use crate::config::{XtaskError, valid_username};
use crate::paths::WorkspacePaths;

/// Default SSH port for remote updates.
pub const DEFAULT_UPDATE_PORT: u16 = 22;

/// Parsed options for `cargo xtask update`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdateOptions {
    /// Non-root SSH account name on the target machine.
    pub user: String,
    /// Hostname or IP address of the target Ferrite board.
    pub host: String,
    /// SSH TCP port (default 22).
    pub port: u16,
    /// Optional SSH private key path.
    pub identity: Option<PathBuf>,
    /// Local `kernel8.img` to upload.
    pub kernel: PathBuf,
    /// Local `system.img` to upload.
    pub system: PathBuf,
    /// Install images without rebooting the remote machine.
    pub no_reboot: bool,
}

/// Command line specification for `xtask update`.
pub fn command() -> Command {
    Command::new("xtask update")
        .about("Upload kernel8.img and system.img over SSH, install to /boot and reboot")
        .option('p', "port", "PORT", "SSH port on the target (default 22)")
        .option('i', "identity", "FILE", "SSH private key file")
        .option(
            None,
            "kernel",
            "FILE",
            "Kernel image path (default kernel8.img)",
        )
        .option(
            None,
            "system",
            "FILE",
            "System image path (default system.img)",
        )
        .flag(
            None,
            "no-reboot",
            "Install new boot files without rebooting",
        )
        .positional("USER@HOST", "Remote administrator account and host", 1, 1)
}

/// Parses arguments for `xtask update`.
pub fn parse_args(paths: &WorkspacePaths, args: &[String]) -> Result<UpdateOptions, XtaskError> {
    let cmd = command();
    let matches = cmd.parse(args)?;
    let target = matches
        .positional(0)
        .ok_or_else(|| cmd.error("missing USER@HOST target"))?;
    let Some((user, host)) = target.split_once('@') else {
        return Err(cmd.error("target must be in USER@HOST form").into());
    };
    if user == "root" {
        return Err(cmd
            .error("root SSH login is disabled, specify an administrator user")
            .into());
    }
    if !valid_username(user) {
        return Err(cmd.error("invalid SSH username").into());
    }
    if host.is_empty()
        || host.contains('@')
        || host.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(cmd.error("invalid target host").into());
    }

    let port: u16 = matches.parsed("port")?.unwrap_or(DEFAULT_UPDATE_PORT);
    if port == 0 {
        return Err(cmd.error("--port must be between 1 and 65535").into());
    }

    Ok(UpdateOptions {
        user: user.to_string(),
        host: host.to_string(),
        port,
        identity: matches.value("identity").map(PathBuf::from),
        kernel: matches
            .value("kernel")
            .map(PathBuf::from)
            .unwrap_or_else(|| paths.kernel_image()),
        system: matches
            .value("system")
            .map(PathBuf::from)
            .unwrap_or_else(|| paths.system_image()),
        no_reboot: matches.flag("no-reboot"),
    })
}

/// Executes `xtask update` (stub until Track 15 implementation).
pub fn execute(_paths: &WorkspacePaths, _opts: &UpdateOptions) -> Result<(), XtaskError> {
    Err(XtaskError::not_implemented(
        "update",
        "remote system update is not implemented yet",
    ))
}

/// Parses arguments and runs `xtask update`.
pub fn run(paths: &WorkspacePaths, args: &[String]) -> Result<(), XtaskError> {
    let opts = parse_args(paths, args)?;
    execute(paths, &opts)
}
