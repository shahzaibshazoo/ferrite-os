//! `cargo xtask image`: MBR disk image builder (FAT32 boot + ext2 `ferrite-data`).
//!
//! Owned by Track 15 after `iface-xtask`.

use std::path::PathBuf;

use fe_util::args::Command;

use crate::config::{
    DEFAULT_HOSTNAME, DEFAULT_KEYBOARD, DEFAULT_THEME, DEFAULT_TIMEZONE, DisplayResolution,
    ImageConfig, SetupConf, XtaskError, canonical_theme, parse_byte_size,
};
use crate::paths::{BOOT_PARTITION_SIZE_BYTES, DEFAULT_DISK_SIZE_BYTES, WorkspacePaths};

/// Parsed options for `cargo xtask image`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImageOptions {
    /// Validated disk image and optional first-boot setup settings.
    pub config: ImageConfig,
    /// Optional path to an OpenSSH public key file read during execution.
    pub ssh_key_file: Option<PathBuf>,
}

/// Command line specification for `xtask image`.
pub fn command() -> Command {
    Command::new("xtask image")
        .about("Create a bootable MBR disk image with FAT32 boot and ext2 ferrite-data")
        .option('o', "output", "FILE", "Output disk image path")
        .option(None, "size", "SIZE", "Total disk image size (default 1G)")
        .option(
            None,
            "boot-size",
            "SIZE",
            "FAT32 boot partition size (default 256M)",
        )
        .option(None, "user", "NAME", "First-boot administrator username")
        .flag(
            None,
            "password",
            "Prompt on the terminal without echo for the initial password",
        )
        .option(
            None,
            "password-hash",
            "HASH",
            "Precomputed argon2id PHC hash for /boot/setup.conf",
        )
        .option(
            None,
            "ssh-key",
            "FILE",
            "OpenSSH public key file installed for the initial user",
        )
        .option(
            None,
            "hostname",
            "NAME",
            "Initial hostname (default ferrite)",
        )
        .option(None, "timezone", "ZONE", "IANA time zone (default UTC)")
        .option(None, "keyboard", "LAYOUT", "Keyboard layout (default us)")
        .option(
            None,
            "theme",
            "NAME",
            "Initial desktop theme (default core-light)",
        )
        .option(
            None,
            "resolution",
            "WxH",
            "HDMI mode: 1280x720 or 1920x1080 (default 1280x720)",
        )
        .flag(
            None,
            "no-sparse",
            "Write full zero blocks instead of a sparse image file",
        )
}

/// Parses arguments for `xtask image`.
pub fn parse_args(paths: &WorkspacePaths, args: &[String]) -> Result<ImageOptions, XtaskError> {
    let cmd = command();
    let matches = cmd.parse(args)?;

    let output = matches
        .value("output")
        .map(PathBuf::from)
        .unwrap_or_else(|| paths.disk_image());
    let size_bytes = match matches.value("size") {
        Some(v) => parse_byte_size(v)?,
        None => DEFAULT_DISK_SIZE_BYTES,
    };
    let boot_size_bytes = match matches.value("boot-size") {
        Some(v) => parse_byte_size(v)?,
        None => BOOT_PARTITION_SIZE_BYTES,
    };
    let resolution = match matches.value("resolution") {
        Some(v) => DisplayResolution::parse(v)?,
        None => DisplayResolution::default(),
    };
    let sparse = !matches.flag("no-sparse");

    let user = matches.value("user");
    let password_flag = matches.flag("password");
    let password_hash = matches.value("password-hash");
    let ssh_key_file = matches.value("ssh-key").map(PathBuf::from);
    let hostname = matches.value("hostname");
    let timezone = matches.value("timezone");
    let keyboard = matches.value("keyboard");
    let theme = matches.value("theme");

    if password_flag && password_hash.is_some() {
        return Err(cmd
            .error("--password and --password-hash cannot be combined")
            .into());
    }

    let any_setup = user.is_some()
        || password_flag
        || password_hash.is_some()
        || ssh_key_file.is_some()
        || hostname.is_some()
        || timezone.is_some()
        || keyboard.is_some()
        || theme.is_some();

    let (setup, prompt_password) = if any_setup {
        let Some(username) = user else {
            return Err(cmd
                .error("--user is required when writing /boot/setup.conf options")
                .into());
        };
        let raw_theme = theme.unwrap_or(DEFAULT_THEME);
        let canonical = canonical_theme(raw_theme).ok_or_else(|| {
            XtaskError::config(
                "theme",
                "unknown theme, expected one of core-light, core-dark, basalt, paper, moss, high-contrast",
            )
        })?;
        let mut conf = SetupConf::new(username);
        conf.password_hash = password_hash.map(str::to_string);
        conf.hostname = hostname.unwrap_or(DEFAULT_HOSTNAME).to_string();
        conf.timezone = timezone.unwrap_or(DEFAULT_TIMEZONE).to_string();
        conf.keyboard = keyboard.unwrap_or(DEFAULT_KEYBOARD).to_string();
        conf.theme = canonical.to_string();

        // Ask on the terminal without echo when neither hash nor SSH key was supplied.
        let need_prompt = password_flag || (password_hash.is_none() && ssh_key_file.is_none());
        (Some(conf), need_prompt)
    } else {
        (None, false)
    };

    let config = ImageConfig {
        output,
        size_bytes,
        boot_size_bytes,
        resolution,
        setup,
        prompt_password,
        sparse,
    };

    // Defer auth-presence validation when ssh_key_file is loaded during execute.
    if ssh_key_file.is_some() {
        let mut check = config.clone();
        if let Some(s) = &mut check.setup
            && s.password_hash.is_none()
        {
            check.prompt_password = true;
        }
        check.validate()?;
    } else {
        config.validate()?;
    }

    Ok(ImageOptions {
        config,
        ssh_key_file,
    })
}

/// Executes `xtask image` (stub until Track 15 implementation).
pub fn execute(_paths: &WorkspacePaths, _opts: &ImageOptions) -> Result<(), XtaskError> {
    Err(XtaskError::not_implemented(
        "image",
        "disk image creation is not implemented yet",
    ))
}

/// Parses arguments and runs `xtask image`.
pub fn run(paths: &WorkspacePaths, args: &[String]) -> Result<(), XtaskError> {
    let opts = parse_args(paths, args)?;
    execute(paths, &opts)
}
