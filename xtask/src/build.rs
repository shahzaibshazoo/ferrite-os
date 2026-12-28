//! `cargo xtask build`: kernel, user binaries and romfs `system.img` builder.
//!
//! Owned by Track 15 after `iface-xtask`.

use std::path::PathBuf;

use fe_util::args::Command;

use crate::config::XtaskError;
use crate::paths::WorkspacePaths;

/// Parsed options for `cargo xtask build`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BuildOptions {
    /// Build only `kernel8.img`.
    pub kernel_only: bool,
    /// Build only user programs and `system.img`.
    pub user_only: bool,
    /// Verify existing ELFs without invoking cargo build.
    pub check_only: bool,
    /// Directory where `kernel8.img` and `system.img` are written.
    pub output_dir: PathBuf,
}

/// Command line specification for `xtask build`.
pub fn command() -> Command {
    Command::new("xtask build")
        .about("Build kernel8.img, user binaries and system.img")
        .flag(None, "kernel-only", "Build only the kernel and kernel8.img")
        .flag(None, "user-only", "Build only user programs and system.img")
        .flag(
            None,
            "check-only",
            "Verify already-built ELFs without compiling",
        )
        .option(
            'o',
            "output-dir",
            "DIR",
            "Output directory for kernel8.img and system.img",
        )
}

/// Parses arguments for `xtask build`.
pub fn parse_args(paths: &WorkspacePaths, args: &[String]) -> Result<BuildOptions, XtaskError> {
    let cmd = command();
    let matches = cmd.parse(args)?;
    let kernel_only = matches.flag("kernel-only");
    let user_only = matches.flag("user-only");
    if kernel_only && user_only {
        return Err(cmd
            .error("--kernel-only and --user-only cannot be combined")
            .into());
    }
    let output_dir = matches
        .value("output-dir")
        .map(PathBuf::from)
        .unwrap_or_else(|| paths.target_dir.clone());
    Ok(BuildOptions {
        kernel_only,
        user_only,
        check_only: matches.flag("check-only"),
        output_dir,
    })
}

/// Executes `xtask build` (stub until Track 15 implementation).
pub fn execute(_paths: &WorkspacePaths, _opts: &BuildOptions) -> Result<(), XtaskError> {
    Err(XtaskError::not_implemented(
        "build",
        "kernel and system image build is not implemented yet",
    ))
}

/// Parses arguments and runs `xtask build`.
pub fn run(paths: &WorkspacePaths, args: &[String]) -> Result<(), XtaskError> {
    let opts = parse_args(paths, args)?;
    execute(paths, &opts)
}
