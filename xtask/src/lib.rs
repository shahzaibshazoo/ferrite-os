//! Host build, image, emulator, flashing and remote update tool for Ferrite OS.
//!
//! Shared types live in [`config`] and [`paths`]. Each subcommand owns one file
//! so image/provisioning work (`build`, `image`, `flash`, `update`) and
//! emulator/testing work (`run`, `test`) develop without file overlap.
#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod build;
pub mod config;
pub mod flash;
pub mod image;
pub mod paths;
pub mod run;
pub mod test;
pub mod update;

use std::fmt::Write as _;
use std::process::ExitCode;

pub use config::{DisplayResolution, ImageConfig, SetupConf, XtaskError};
pub use paths::WorkspacePaths;

/// Subcommands supported by `cargo xtask`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Subcommand {
    /// Compile kernel8.img, user programs and system.img.
    Build,
    /// Build a bootable MBR disk image with FAT32 boot and ext2 data.
    Image,
    /// Launch Ferrite OS inside QEMU `raspi4b`.
    Run,
    /// Run headless end-to-end tests in QEMU.
    Test,
    /// Write a disk image to a removable USB or MMC device.
    Flash,
    /// Update kernel8.img and system.img on a running board over SSH.
    Update,
}

/// Canonical command table displayed by `cargo xtask --help`.
pub const COMMAND_TABLE: &[(Subcommand, &str, &str)] = &[
    (
        Subcommand::Build,
        "build",
        "Compile kernel8.img, user binaries and system.img",
    ),
    (
        Subcommand::Image,
        "image",
        "Create a bootable MBR disk image with FAT32 boot and ext2 data",
    ),
    (
        Subcommand::Run,
        "run",
        "Boot Ferrite OS in the Raspberry Pi 4 QEMU emulator",
    ),
    (
        Subcommand::Test,
        "test",
        "Run headless end to end tests in QEMU",
    ),
    (
        Subcommand::Flash,
        "flash",
        "Write a disk image to a removable USB or MMC device",
    ),
    (
        Subcommand::Update,
        "update",
        "Upload new boot images over SSH and reboot",
    ),
];

impl Subcommand {
    /// Looks up a subcommand by CLI name.
    pub fn from_name(name: &str) -> Option<Self> {
        COMMAND_TABLE
            .iter()
            .find(|(_, label, _)| *label == name)
            .map(|(cmd, _, _)| *cmd)
    }

    /// Returns the CLI name of this subcommand.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Build => "build",
            Self::Image => "image",
            Self::Run => "run",
            Self::Test => "test",
            Self::Flash => "flash",
            Self::Update => "update",
        }
    }
}

/// Formats top-level help text for `cargo xtask`.
pub fn top_level_help() -> String {
    let mut out = String::from(
        "Build images, run the emulator and drive end to end tests for Ferrite OS.\n\n\
         Usage: cargo xtask <COMMAND> [OPTIONS]\n\n\
         Commands:\n",
    );
    for (_, name, summary) in COMMAND_TABLE {
        let _ = writeln!(out, "  {name:<8} {summary}");
    }
    out.push_str(
        "\nOptions:\n  -h, --help     Show this help\n  -V, --version  Show the version\n\n\
         Run 'cargo xtask <COMMAND> --help' for command options.",
    );
    out
}

/// Parses the top-level subcommand and returns the remaining subcommand arguments.
pub fn parse_subcommand(args: &[String]) -> Result<(Subcommand, &[String]), XtaskError> {
    let Some((first, rest)) = args.split_first() else {
        return Err(XtaskError::Usage(
            "xtask: missing command. Run 'cargo xtask --help' for usage.".to_string(),
        ));
    };
    match first.as_str() {
        "-h" | "--help" => Err(XtaskError::Help(top_level_help())),
        "-V" | "--version" => Err(XtaskError::Help(format!(
            "xtask {}",
            env!("CARGO_PKG_VERSION")
        ))),
        "help" => {
            if let Some(target) = rest.first() {
                if let Some(cmd) = Subcommand::from_name(target) {
                    let help_text = match cmd {
                        Subcommand::Build => build::command().help(),
                        Subcommand::Image => image::command().help(),
                        Subcommand::Run => run::command().help(),
                        Subcommand::Test => test::command().help(),
                        Subcommand::Flash => flash::command().help(),
                        Subcommand::Update => update::command().help(),
                    };
                    Err(XtaskError::Help(help_text))
                } else {
                    Err(XtaskError::Usage(format!(
                        "xtask: unknown command '{target}'. Run 'cargo xtask --help' for usage."
                    )))
                }
            } else {
                Err(XtaskError::Help(top_level_help()))
            }
        }
        other => match Subcommand::from_name(other) {
            Some(cmd) => Ok((cmd, rest)),
            None => Err(XtaskError::Usage(format!(
                "xtask: unknown command '{other}'. Run 'cargo xtask --help' for usage."
            ))),
        },
    }
}

/// Dispatches CLI arguments (excluding argv[0]) to the selected command module.
pub fn dispatch(paths: &WorkspacePaths, args: &[String]) -> Result<(), XtaskError> {
    let (cmd, rest) = parse_subcommand(args)?;
    match cmd {
        Subcommand::Build => build::run(paths, rest),
        Subcommand::Image => image::run(paths, rest),
        Subcommand::Run => run::run(paths, rest),
        Subcommand::Test => test::run(paths, rest),
        Subcommand::Flash => flash::run(paths, rest),
        Subcommand::Update => update::run(paths, rest),
    }
}

/// Process entry point used by `src/main.rs`.
pub fn cli_main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let paths = WorkspacePaths::discover();
    match dispatch(&paths, &args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(XtaskError::Help(text)) => {
            println!("{text}");
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("{err}");
            ExitCode::from(err.exit_code().clamp(0, 255) as u8)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{EXIT_FAILURE, EXIT_OK, EXIT_USAGE};
    use std::path::PathBuf;

    fn args(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_string()).collect()
    }

    fn paths() -> WorkspacePaths {
        WorkspacePaths::new("/repo", "/target")
    }

    #[core::prelude::v1::test]
    fn top_level_help_and_version_exit_zero() {
        let err = dispatch(&paths(), &args(&["--help"])).unwrap_err();
        assert_eq!(err.exit_code(), EXIT_OK);
        let msg = err.to_string();
        for (_, name, _) in COMMAND_TABLE {
            assert!(msg.contains(name), "help missing command {name}");
        }

        let ver = dispatch(&paths(), &args(&["--version"])).unwrap_err();
        assert_eq!(ver.exit_code(), EXIT_OK);
        assert!(ver.to_string().starts_with("xtask "));

        let sub_help = dispatch(&paths(), &args(&["help", "image"])).unwrap_err();
        assert_eq!(sub_help.exit_code(), EXIT_OK);
        assert!(sub_help.to_string().contains("--user"));
    }

    #[core::prelude::v1::test]
    fn missing_or_unknown_command_exits_two() {
        let missing = dispatch(&paths(), &[]).unwrap_err();
        assert_eq!(missing.exit_code(), EXIT_USAGE);

        let unknown = dispatch(&paths(), &args(&["bogus"])).unwrap_err();
        assert_eq!(unknown.exit_code(), EXIT_USAGE);
        assert!(unknown.to_string().contains("bogus"));

        let unknown_help = dispatch(&paths(), &args(&["help", "bogus"])).unwrap_err();
        assert_eq!(unknown_help.exit_code(), EXIT_USAGE);
    }

    #[core::prelude::v1::test]
    fn all_subcommands_dispatch_to_stubs_with_exit_one() {
        let cases: &[(&str, &[&str])] = &[
            ("build", &["build"]),
            ("image", &["image"]),
            ("run", &["run"]),
            ("test", &["test"]),
            ("flash", &["flash", "/dev/sdb"]),
            ("update", &["update", "alice@ferrite.local"]),
        ];
        for (expected, argv) in cases {
            let err = dispatch(&paths(), &args(argv)).unwrap_err();
            assert_eq!(
                err.exit_code(),
                EXIT_FAILURE,
                "expected exit 1 for {expected}, got {err:?}"
            );
            assert!(
                matches!(err, XtaskError::NotImplemented { command, .. } if command == *expected),
                "unexpected error for {expected}: {err:?}"
            );
        }
    }

    #[core::prelude::v1::test]
    fn all_subcommands_support_help_flag() {
        for (_, name, _) in COMMAND_TABLE {
            let err = dispatch(&paths(), &args(&[name, "--help"])).unwrap_err();
            assert_eq!(err.exit_code(), EXIT_OK, "{name} --help should exit 0");
            assert!(err.to_string().contains(&format!("xtask {name}")));
        }
    }

    #[core::prelude::v1::test]
    fn subcommand_option_parsing_and_validation() {
        let p = paths();
        let hash = "$argon2id$v=19$m=19456,t=2,p=1$AAAAAAAAAAAAAAAAAAAAAA$BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBA";

        let img = image::parse_args(
            &p,
            &args(&[
                "--size",
                "2G",
                "--resolution",
                "1920x1080",
                "--user",
                "alice",
                "--password-hash",
                hash,
                "--hostname",
                "pi4",
                "--timezone",
                "UTC",
                "--theme",
                "core-dark",
            ]),
        )
        .expect("valid image args");
        assert_eq!(img.config.size_bytes, 2 * 1024 * 1024 * 1024);
        assert_eq!(img.config.resolution, DisplayResolution::Fhd1080);
        assert!(!img.config.prompt_password);
        assert_eq!(img.config.setup.as_ref().unwrap().user, "alice");

        let img_prompt = image::parse_args(&p, &args(&["--user", "alice"]))
            .expect("user without hash or key prompts for password");
        assert!(img_prompt.config.prompt_password);

        let run_opts = run::parse_args(
            &p,
            &args(&[
                "--headless",
                "--usb",
                "--ssh-port",
                "2200",
                "--click",
                "100,200",
            ]),
        )
        .expect("valid run args");
        assert!(run_opts.headless);
        assert!(run_opts.usb);
        assert_eq!(run_opts.ssh_port, 2200);
        assert_eq!(run_opts.click, Some(run::ClickPoint { x: 100, y: 200 }));

        let test_opts = test::parse_args(&p, &args(&["--timeout", "90", "boot", "ssh"]))
            .expect("valid test args");
        assert_eq!(test_opts.timeout_secs, 90);
        assert_eq!(test_opts.tests, vec!["boot", "ssh"]);

        let flash_opts =
            flash::parse_args(&p, &args(&["--dry-run", "/dev/mmcblk0"])).expect("valid flash args");
        assert!(flash_opts.dry_run);
        assert_eq!(flash_opts.device, PathBuf::from("/dev/mmcblk0"));
        assert_eq!(
            flash::parse_args(&p, &args(&["sdb"]))
                .unwrap_err()
                .exit_code(),
            EXIT_USAGE
        );

        let upd = update::parse_args(&p, &args(&["--port", "2222", "alice@192.168.1.5"]))
            .expect("valid update args");
        assert_eq!(upd.user, "alice");
        assert_eq!(upd.host, "192.168.1.5");
        assert_eq!(upd.port, 2222);

        let root_upd = update::parse_args(&p, &args(&["root@192.168.1.5"])).unwrap_err();
        assert_eq!(root_upd.exit_code(), EXIT_USAGE);

        let conflict = build::parse_args(&p, &args(&["--kernel-only", "--user-only"])).unwrap_err();
        assert_eq!(conflict.exit_code(), EXIT_USAGE);
    }
}
