//! `cargo xtask run`: QEMU `raspi4b` emulator runner and QMP control.
//!
//! Owned by Track 16 after `iface-xtask`.

use std::path::PathBuf;

use fe_util::args::Command;

use crate::config::XtaskError;
use crate::paths::WorkspacePaths;

/// Default host TCP port forwarded to guest SSH port 22.
pub const DEFAULT_SSH_PORT: u16 = 2222;

/// Default delay in seconds before capturing a QMP screenshot.
pub const DEFAULT_SCREENSHOT_DELAY_SECS: u64 = 5;

/// Screen coordinate pair for QMP `--click X,Y`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClickPoint {
    /// Horizontal pixel coordinate.
    pub x: u32,
    /// Vertical pixel coordinate.
    pub y: u32,
}

impl ClickPoint {
    /// Parses `X,Y` pixel coordinates.
    pub fn parse(text: &str) -> Result<Self, XtaskError> {
        let Some((x_str, y_str)) = text.split_once(',') else {
            return Err(XtaskError::config("click", "expected X,Y coordinates"));
        };
        let x = x_str
            .trim()
            .parse::<u32>()
            .map_err(|_| XtaskError::config("click", "invalid X coordinate"))?;
        let y = y_str
            .trim()
            .parse::<u32>()
            .map_err(|_| XtaskError::config("click", "invalid Y coordinate"))?;
        Ok(Self { x, y })
    }
}

/// Parsed options for `cargo xtask run`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunOptions {
    /// Disk image attached as SD card or USB mass storage.
    pub image: PathBuf,
    /// Flat kernel binary passed to QEMU `-kernel`.
    pub kernel: PathBuf,
    /// Initial ramdisk passed to QEMU `-initrd`.
    pub initrd: PathBuf,
    /// Device tree blob passed to QEMU `-dtb`.
    pub dtb: PathBuf,
    /// Extra kernel command line arguments for `-append`.
    pub append: Option<String>,
    /// Host TCP port forwarded to guest port 22 (`0` disables forwarding).
    pub ssh_port: u16,
    /// Attach USB xHCI controller, keyboard, tablet and USB disk instead of SD.
    pub usb: bool,
    /// Run without a graphical window (`-display none`).
    pub headless: bool,
    /// Optional path where QMP `screendump` saves a screenshot.
    pub screenshot: Option<PathBuf>,
    /// Seconds to wait before taking `--screenshot`.
    pub screenshot_delay_secs: u64,
    /// Optional key sequence delivered over QMP `input-send-event`.
    pub keys: Option<String>,
    /// Optional pointer click coordinates delivered over QMP `input-send-event`.
    pub click: Option<ClickPoint>,
    /// Optional wall-clock timeout in seconds before terminating QEMU.
    pub timeout_secs: Option<u64>,
}

/// Command line specification for `xtask run`.
pub fn command() -> Command {
    Command::new("xtask run")
        .about("Boot Ferrite OS in the Raspberry Pi 4 QEMU emulator")
        .option(
            None,
            "image",
            "FILE",
            "Disk image path (default ferrite.img)",
        )
        .option(
            None,
            "kernel",
            "FILE",
            "Kernel binary path (default kernel8.img)",
        )
        .option(
            None,
            "initrd",
            "FILE",
            "System ramdisk path (default system.img)",
        )
        .option(
            None,
            "append",
            "ARGS",
            "Extra kernel command line arguments",
        )
        .option(
            None,
            "ssh-port",
            "PORT",
            "Host port forwarded to guest SSH port 22 (default 2222, 0 off)",
        )
        .flag(
            None,
            "usb",
            "Attach emulated xHCI USB controller, keyboard, tablet and disk",
        )
        .flag(None, "headless", "Run QEMU without a graphical window")
        .option(
            None,
            "screenshot",
            "FILE",
            "Capture a framebuffer screenshot through QMP",
        )
        .option(
            None,
            "screenshot-delay",
            "SECS",
            "Delay in seconds before screenshot capture (default 5)",
        )
        .option(None, "keys", "SPEC", "Send key events through QMP")
        .option(
            None,
            "click",
            "X,Y",
            "Send pointer click at X,Y through QMP",
        )
        .option(
            None,
            "timeout",
            "SECS",
            "Stop the emulator after SECS seconds",
        )
}

/// Parses arguments for `xtask run`.
pub fn parse_args(paths: &WorkspacePaths, args: &[String]) -> Result<RunOptions, XtaskError> {
    let cmd = command();
    let matches = cmd.parse(args)?;

    let ssh_port: u16 = matches.parsed("ssh-port")?.unwrap_or(DEFAULT_SSH_PORT);
    let screenshot_delay_secs: u64 = matches
        .parsed("screenshot-delay")?
        .unwrap_or(DEFAULT_SCREENSHOT_DELAY_SECS);
    let timeout_secs: Option<u64> = matches.parsed("timeout")?;
    if timeout_secs == Some(0) {
        return Err(cmd.error("--timeout must be greater than zero").into());
    }
    let click = matches.value("click").map(ClickPoint::parse).transpose()?;

    Ok(RunOptions {
        image: matches
            .value("image")
            .map(PathBuf::from)
            .unwrap_or_else(|| paths.disk_image()),
        kernel: matches
            .value("kernel")
            .map(PathBuf::from)
            .unwrap_or_else(|| paths.kernel_image()),
        initrd: matches
            .value("initrd")
            .map(PathBuf::from)
            .unwrap_or_else(|| paths.system_image()),
        dtb: paths.dtb_file(),
        append: matches.value("append").map(str::to_string),
        ssh_port,
        usb: matches.flag("usb"),
        headless: matches.flag("headless"),
        screenshot: matches.value("screenshot").map(PathBuf::from),
        screenshot_delay_secs,
        keys: matches.value("keys").map(str::to_string),
        click,
        timeout_secs,
    })
}

/// Executes `xtask run` (stub until Track 16 implementation).
pub fn execute(_paths: &WorkspacePaths, _opts: &RunOptions) -> Result<(), XtaskError> {
    Err(XtaskError::not_implemented(
        "run",
        "emulator runner is not implemented yet",
    ))
}

/// Parses arguments and runs `xtask run`.
pub fn run(paths: &WorkspacePaths, args: &[String]) -> Result<(), XtaskError> {
    let opts = parse_args(paths, args)?;
    execute(paths, &opts)
}
