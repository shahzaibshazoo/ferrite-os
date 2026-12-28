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
        .flag(
            None,
            "no-password",
            "Skip the password prompt when --ssh-key is given (sudo needs a password later)",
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
    let no_password = matches.flag("no-password");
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
    if no_password && (password_flag || password_hash.is_some()) {
        return Err(cmd
            .error("--no-password cannot be combined with --password or --password-hash")
            .into());
    }
    if no_password && ssh_key_file.is_none() {
        return Err(cmd.error("--no-password requires --ssh-key").into());
    }

    let any_setup = user.is_some()
        || password_flag
        || password_hash.is_some()
        || no_password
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

        // Keep asking for a password even with --ssh-key so sudo works on first
        // boot, unless the caller explicitly opted out with --no-password.
        let need_prompt = password_flag || (password_hash.is_none() && !no_password);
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{EXIT_FAILURE, EXIT_USAGE};

    const SAMPLE_HASH: &str = "$argon2id$v=19$m=19456,t=2,p=1$AAAAAAAAAAAAAAAAAAAAAA$BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBA";

    fn args(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_string()).collect()
    }

    fn paths() -> WorkspacePaths {
        WorkspacePaths::new("/repo", "/target")
    }

    #[test]
    fn image_ssh_key_still_prompts_for_password_unless_no_password_is_passed() {
        let p = paths();
        let with_key = parse_args(
            &p,
            &args(&["--user", "alice", "--ssh-key", "id_ed25519.pub"]),
        )
        .expect("user with ssh-key should succeed");
        assert!(with_key.config.prompt_password);
        assert_eq!(with_key.ssh_key_file, Some(PathBuf::from("id_ed25519.pub")));
        assert_eq!(with_key.config.setup.as_ref().unwrap().password_hash, None);

        let key_only = parse_args(
            &p,
            &args(&[
                "--user",
                "alice",
                "--ssh-key",
                "id_ed25519.pub",
                "--no-password",
            ]),
        )
        .expect("user with ssh-key and --no-password should succeed");
        assert!(!key_only.config.prompt_password);
        assert_eq!(key_only.ssh_key_file, Some(PathBuf::from("id_ed25519.pub")));
        assert_eq!(key_only.config.setup.as_ref().unwrap().password_hash, None);

        let key_and_password = parse_args(
            &p,
            &args(&[
                "--user",
                "alice",
                "--ssh-key",
                "id_ed25519.pub",
                "--password",
            ]),
        )
        .expect("user with ssh-key and --password should succeed");
        assert!(key_and_password.config.prompt_password);

        let key_and_hash = parse_args(
            &p,
            &args(&[
                "--user",
                "alice",
                "--ssh-key",
                "id_ed25519.pub",
                "--password-hash",
                SAMPLE_HASH,
            ]),
        )
        .expect("user with ssh-key and --password-hash should succeed");
        assert!(!key_and_hash.config.prompt_password);
        assert_eq!(
            key_and_hash
                .config
                .setup
                .as_ref()
                .unwrap()
                .password_hash
                .as_deref(),
            Some(SAMPLE_HASH)
        );

        let help = command().help();
        assert!(help.contains("--no-password"));
    }

    #[test]
    fn image_rejects_conflicting_or_standalone_no_password() {
        let p = paths();
        for bad in [
            &["--user", "alice", "--no-password"][..],
            &["--no-password"][..],
            &["--ssh-key", "id_ed25519.pub", "--no-password"][..],
            &[
                "--user",
                "alice",
                "--ssh-key",
                "id_ed25519.pub",
                "--no-password",
                "--password",
            ][..],
            &[
                "--user",
                "alice",
                "--ssh-key",
                "id_ed25519.pub",
                "--no-password",
                "--password-hash",
                SAMPLE_HASH,
            ][..],
        ] {
            let err = parse_args(&p, &args(bad)).unwrap_err();
            assert_eq!(
                err.exit_code(),
                EXIT_USAGE,
                "expected usage error for {bad:?}"
            );
        }

        let bad_host = parse_args(
            &p,
            &args(&[
                "--user",
                "alice",
                "--ssh-key",
                "id_ed25519.pub",
                "--hostname",
                "-bad",
            ]),
        )
        .unwrap_err();
        assert_eq!(bad_host.exit_code(), EXIT_FAILURE);

        let bad_tz = parse_args(
            &p,
            &args(&[
                "--user",
                "alice",
                "--ssh-key",
                "id_ed25519.pub",
                "--no-password",
                "--timezone",
                "Mars/Olympus",
            ]),
        )
        .unwrap_err();
        assert_eq!(bad_tz.exit_code(), EXIT_FAILURE);
    }
}
