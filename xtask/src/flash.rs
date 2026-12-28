//! `cargo xtask flash`: safe removable USB/MMC image writer with read-back check.
//!
//! Owned by Track 15 after `iface-xtask`.

use std::path::PathBuf;

use fe_util::args::Command;

use crate::config::XtaskError;
use crate::paths::WorkspacePaths;

/// Parsed options for `cargo xtask flash`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FlashOptions {
    /// Whole removable block device path (for example `/dev/sdb` or `/dev/mmcblk0`).
    pub device: PathBuf,
    /// Disk image written to `device`.
    pub image: PathBuf,
    /// Validate and display target device info without writing blocks.
    pub dry_run: bool,
}

/// Command line specification for `xtask flash`.
pub fn command() -> Command {
    Command::new("xtask flash")
        .about("Write a Ferrite disk image to a removable USB or MMC device")
        .option(
            None,
            "image",
            "FILE",
            "Disk image path (default ferrite.img)",
        )
        .flag(
            None,
            "dry-run",
            "Check the target device and print its details without writing",
        )
        .positional("DEVICE", "Whole removable block device under /dev", 1, 1)
}

/// Parses arguments for `xtask flash`.
pub fn parse_args(paths: &WorkspacePaths, args: &[String]) -> Result<FlashOptions, XtaskError> {
    let cmd = command();
    let matches = cmd.parse(args)?;
    let device_str = matches
        .positional(0)
        .ok_or_else(|| cmd.error("missing DEVICE argument"))?;
    if !device_str.starts_with("/dev/") || device_str.len() <= "/dev/".len() {
        return Err(cmd
            .error("DEVICE must be a whole block device path under /dev/")
            .into());
    }
    Ok(FlashOptions {
        device: PathBuf::from(device_str),
        image: matches
            .value("image")
            .map(PathBuf::from)
            .unwrap_or_else(|| paths.disk_image()),
        dry_run: matches.flag("dry-run"),
    })
}

/// Executes `xtask flash` (stub until Track 15 implementation).
pub fn execute(_paths: &WorkspacePaths, _opts: &FlashOptions) -> Result<(), XtaskError> {
    Err(XtaskError::not_implemented(
        "flash",
        "removable device flashing is not implemented yet",
    ))
}

/// Parses arguments and runs `xtask flash`.
pub fn run(paths: &WorkspacePaths, args: &[String]) -> Result<(), XtaskError> {
    let opts = parse_args(paths, args)?;
    execute(paths, &opts)
}
