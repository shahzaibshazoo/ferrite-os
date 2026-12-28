//! `cargo xtask test`: headless end-to-end QEMU test runner.
//!
//! Owned by Track 16 after `iface-xtask`.

use std::path::PathBuf;

use fe_util::args::Command;

use crate::config::XtaskError;
use crate::paths::WorkspacePaths;

/// Default per-test timeout in seconds.
pub const DEFAULT_TEST_TIMEOUT_SECS: u64 = 60;

/// Parsed options for `cargo xtask test`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TestOptions {
    /// Disk image booted by the end-to-end suite.
    pub image: PathBuf,
    /// Print available named end-to-end tests and exit.
    pub list: bool,
    /// Maximum runtime in seconds per individual test.
    pub timeout_secs: u64,
    /// Keep temporary serial logs, keys and screenshots in `$CARGO_TARGET_DIR/tmp`.
    pub keep_artifacts: bool,
    /// Specific test names to run (empty runs all tests).
    pub tests: Vec<String>,
}

/// Command line specification for `xtask test`.
pub fn command() -> Command {
    Command::new("xtask test")
        .about("Boot the image headless in QEMU and run end to end tests")
        .option(
            None,
            "image",
            "FILE",
            "Disk image path (default ferrite.img)",
        )
        .flag(None, "list", "List available end to end test names")
        .option(
            None,
            "timeout",
            "SECS",
            "Time limit in seconds for each test (default 60)",
        )
        .flag(
            None,
            "keep-artifacts",
            "Keep serial logs, temporary keys and screenshots",
        )
        .positional(
            "TEST",
            "Named tests to run (runs all tests when omitted)",
            0,
            usize::MAX,
        )
}

/// Parses arguments for `xtask test`.
pub fn parse_args(paths: &WorkspacePaths, args: &[String]) -> Result<TestOptions, XtaskError> {
    let cmd = command();
    let matches = cmd.parse(args)?;
    let timeout_secs: u64 = matches
        .parsed("timeout")?
        .unwrap_or(DEFAULT_TEST_TIMEOUT_SECS);
    if timeout_secs == 0 {
        return Err(cmd.error("--timeout must be greater than zero").into());
    }
    Ok(TestOptions {
        image: matches
            .value("image")
            .map(PathBuf::from)
            .unwrap_or_else(|| paths.disk_image()),
        list: matches.flag("list"),
        timeout_secs,
        keep_artifacts: matches.flag("keep-artifacts"),
        tests: matches.positionals().to_vec(),
    })
}

/// Executes `xtask test` (stub until Track 16 implementation).
pub fn execute(_paths: &WorkspacePaths, _opts: &TestOptions) -> Result<(), XtaskError> {
    Err(XtaskError::not_implemented(
        "test",
        "end to end emulator tests are not implemented yet",
    ))
}

/// Parses arguments and runs `xtask test`.
pub fn run(paths: &WorkspacePaths, args: &[String]) -> Result<(), XtaskError> {
    let opts = parse_args(paths, args)?;
    execute(paths, &opts)
}
