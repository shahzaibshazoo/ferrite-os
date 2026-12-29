//! `cargo xtask run`: QEMU `raspi4b` emulator runner and QMP control.
//!
//! Owned by Track 16 after `iface-xtask`.

use std::env;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command as ProcessCommand, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use fe_util::args::Command;
use fe_util::json::{self, Value};

use crate::config::XtaskError;
use crate::paths::WorkspacePaths;

/// Default host TCP port forwarded to guest SSH port 22.
pub const DEFAULT_SSH_PORT: u16 = 2222;

/// Default delay in seconds before capturing a QMP screenshot.
pub const DEFAULT_SCREENSHOT_DELAY_SECS: u64 = 5;

/// Default horizontal screen resolution in QEMU (matches `DESIGN.md` section 8).
pub const DEFAULT_SCREEN_WIDTH: u32 = 1280;

/// Default vertical screen resolution in QEMU (matches `DESIGN.md` section 8).
pub const DEFAULT_SCREEN_HEIGHT: u32 = 720;

/// Maximum coordinate value accepted by QEMU USB tablet absolute events.
pub const QMP_ABS_MAX: i64 = 32_767;

/// Maximum buffered serial or stderr log size per session (8 MiB).
const MAX_LOG_BYTES: usize = 8 * 1024 * 1024;

/// Maximum accepted QMP JSON response line size (1 MiB).
const MAX_QMP_LINE_BYTES: usize = 1024 * 1024;

/// Maximum image dimension accepted during PPM/PNG conversion or validation.
const MAX_IMAGE_DIM: u32 = 8192;

/// Maximum Unix socket path length kept safely below Linux's 108-byte `sun_path`.
const MAX_UNIX_SOCKET_PATH: usize = 96;

/// Monotonic counter for unique temporary socket and file names within a process.
static TEMP_COUNTER: AtomicU64 = AtomicU64::new(1);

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
    /// Optional explicit Unix socket path for QMP control.
    pub qmp: Option<PathBuf>,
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

/// Launch configuration for building a QEMU `raspi4b` command line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QemuLaunchConfig {
    /// Path to the QEMU binary (`$FERRITE_QEMU` or `$FERRITE_BUILD/bin/qemu-pi4`).
    pub qemu_bin: PathBuf,
    /// Flat kernel image (`kernel8.img`).
    pub kernel: PathBuf,
    /// Device tree blob (`bcm2711-rpi-4-b.dtb`).
    pub dtb: PathBuf,
    /// Optional initial ramdisk (`system.img`).
    pub initrd: Option<PathBuf>,
    /// Optional disk image (`ferrite.img`) attached to SD or USB storage.
    pub disk_image: Option<PathBuf>,
    /// Optional kernel command line string passed to `-append`.
    pub append: Option<String>,
    /// Host loopback port forwarded to guest SSH port 22 (`0` disables forward).
    pub ssh_port: u16,
    /// Use xHCI USB controller, keyboard, tablet and USB disk per `docs/kernel-open.md` section 3.
    pub usb: bool,
    /// Disable graphical window (`-display none`).
    pub headless: bool,
    /// Exit instead of resetting when the guest requests a reboot (`-no-reboot`).
    pub no_reboot: bool,
    /// Optional QMP Unix socket path (`-qmp unix:<path>,server=on,wait=off`).
    pub qmp_socket: Option<PathBuf>,
    /// Optional extra raw arguments appended to the QEMU command line.
    pub extra_args: Vec<String>,
}

/// A single key chord to send via QMP `input-send-event`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyStroke {
    /// QEMU qcode names pressed in order and released in reverse order.
    pub qcodes: Vec<String>,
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
        .option(None, "qmp", "SOCKET", "Unix socket path for QMP control")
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
    let keys = matches.value("keys").map(str::to_string);
    if let Some(ref spec) = keys {
        parse_key_spec(spec)?;
    }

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
        qmp: matches.value("qmp").map(PathBuf::from),
        screenshot: matches.value("screenshot").map(PathBuf::from),
        screenshot_delay_secs,
        keys,
        click,
        timeout_secs,
    })
}

/// Locates the `qemu-pi4` emulator binary via `FERRITE_QEMU`, `FERRITE_BUILD`, or `PATH`.
pub fn resolve_qemu_binary() -> Result<PathBuf, XtaskError> {
    if let Some(path) = env::var_os("FERRITE_QEMU").filter(|v| !v.is_empty()) {
        let p = PathBuf::from(path);
        if p.is_file() {
            return Ok(p);
        }
        return Err(XtaskError::Process {
            program: "qemu-pi4".to_string(),
            reason: format!("FERRITE_QEMU points to missing binary {}", p.display()),
        });
    }

    if let Some(build) = env::var_os("FERRITE_BUILD").filter(|v| !v.is_empty()) {
        let candidate = PathBuf::from(build).join("bin").join("qemu-pi4");
        if candidate.is_file() {
            return Ok(candidate);
        }
    }

    if let Some(path_var) = env::var_os("PATH") {
        for name in ["qemu-pi4", "qemu-system-aarch64"] {
            for dir in env::split_paths(&path_var) {
                let candidate = dir.join(name);
                if candidate.is_file() {
                    return Ok(candidate);
                }
            }
        }
    }

    Err(XtaskError::Process {
        program: "qemu-pi4".to_string(),
        reason: "emulator binary not found, run ./setup.sh or set FERRITE_QEMU".to_string(),
    })
}

/// Allocates an ephemeral TCP port bound strictly on `127.0.0.1`.
pub fn allocate_loopback_port() -> Result<u16, XtaskError> {
    let listener = TcpListener::bind("127.0.0.1:0")
        .map_err(|e| XtaskError::io("allocate loopback TCP port", e))?;
    let port = listener
        .local_addr()
        .map_err(|e| XtaskError::io("read loopback TCP port", e))?
        .port();
    Ok(port)
}

/// Generates a unique Unix socket path guaranteed to stay within Linux `sun_path` limits.
pub fn unique_qmp_socket_path(tmp_dir: &Path, label: &str) -> Result<PathBuf, XtaskError> {
    let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let short_label: String = label
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(16)
        .collect();
    let name = format!("qmp-{short_label}-{pid}-{seq}.sock");
    let candidate = tmp_dir.join(&name);
    let target = if candidate.as_os_str().len() <= MAX_UNIX_SOCKET_PATH {
        fs::create_dir_all(tmp_dir)
            .map_err(|e| XtaskError::io(tmp_dir.display().to_string(), e))?;
        candidate
    } else {
        env::temp_dir().join(format!("fe-{pid}-{seq}.sock"))
    };
    if target.exists() {
        let _ = fs::remove_file(&target);
    }
    Ok(target)
}

/// Builds the full argument vector for `qemu-pi4`.
pub fn build_qemu_args(cfg: &QemuLaunchConfig) -> Vec<String> {
    let mut args = vec![
        "-M".to_string(),
        "raspi4b".to_string(),
        "-kernel".to_string(),
        cfg.kernel.display().to_string(),
        "-dtb".to_string(),
        cfg.dtb.display().to_string(),
    ];

    if let Some(ref initrd) = cfg.initrd {
        args.push("-initrd".to_string());
        args.push(initrd.display().to_string());
    }

    if let Some(ref append) = cfg.append
        && !append.is_empty()
    {
        args.push("-append".to_string());
        args.push(append.clone());
    }

    if cfg.headless {
        args.push("-display".to_string());
        args.push("none".to_string());
    }

    args.push("-serial".to_string());
    args.push("stdio".to_string());

    if cfg.no_reboot {
        args.push("-no-reboot".to_string());
    }

    args.push("-nic".to_string());
    if cfg.ssh_port > 0 {
        args.push(format!("user,hostfwd=tcp:127.0.0.1:{}-:22", cfg.ssh_port));
    } else {
        args.push("user".to_string());
    }

    if cfg.usb {
        // Exact xHCI controller, input and storage flags from docs/kernel-open.md section 3.
        args.push("-device".to_string());
        args.push("qemu-xhci,msi=off,msix=off,id=xhci,bus=pcie.1".to_string());
        args.push("-device".to_string());
        args.push("usb-kbd,bus=xhci.0".to_string());
        args.push("-device".to_string());
        args.push("usb-tablet,bus=xhci.0".to_string());
        if let Some(ref disk) = cfg.disk_image {
            args.push("-drive".to_string());
            args.push(format!(
                "if=none,id=stick,format=raw,file={}",
                disk.display()
            ));
            args.push("-device".to_string());
            args.push("usb-storage,drive=stick,bus=xhci.0".to_string());
        }
    } else if let Some(ref disk) = cfg.disk_image {
        args.push("-drive".to_string());
        args.push(format!("if=sd,format=raw,file={}", disk.display()));
    }

    if let Some(ref sock) = cfg.qmp_socket {
        args.push("-qmp".to_string());
        args.push(format!("unix:{},server=on,wait=off", sock.display()));
    }

    args.extend(cfg.extra_args.iter().cloned());
    args
}

/// Client for the QEMU Machine Protocol (QMP) over a Unix domain socket.
pub struct QmpClient {
    reader: BufReader<UnixStream>,
    writer: UnixStream,
}

impl QmpClient {
    /// Connects to a QMP Unix socket, reads the greeting and enables capabilities.
    pub fn connect(socket_path: &Path, timeout: Duration) -> Result<Self, XtaskError> {
        Self::connect_with_check(socket_path, timeout, || Ok(()))
    }

    fn connect_with_check<F>(
        socket_path: &Path,
        timeout: Duration,
        mut on_retry: F,
    ) -> Result<Self, XtaskError>
    where
        F: FnMut() -> Result<(), XtaskError>,
    {
        let deadline = Instant::now() + timeout;
        let stream = loop {
            on_retry()?;
            match UnixStream::connect(socket_path) {
                Ok(s) => break s,
                Err(err) => {
                    on_retry()?;
                    if Instant::now() >= deadline {
                        return Err(XtaskError::Process {
                            program: "qmp".to_string(),
                            reason: format!(
                                "could not connect to {} within {:.1}s: {err}",
                                socket_path.display(),
                                timeout.as_secs_f64()
                            ),
                        });
                    }
                    thread::sleep(Duration::from_millis(25));
                }
            }
        };

        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(XtaskError::Process {
                program: "qmp".to_string(),
                reason: "timed out during QMP handshake".to_string(),
            });
        }
        stream
            .set_read_timeout(Some(remaining))
            .map_err(|e| XtaskError::io("qmp set_read_timeout", e))?;
        stream
            .set_write_timeout(Some(remaining))
            .map_err(|e| XtaskError::io("qmp set_write_timeout", e))?;

        let writer = stream
            .try_clone()
            .map_err(|e| XtaskError::io("qmp clone stream", e))?;
        let mut client = Self {
            reader: BufReader::new(stream),
            writer,
        };

        let greeting = client.read_json_line(deadline)?;
        if greeting.get("QMP").is_none() {
            return Err(XtaskError::Process {
                program: "qmp".to_string(),
                reason: format!("unexpected QMP greeting: {greeting}"),
            });
        }

        let caps_timeout = deadline
            .saturating_duration_since(Instant::now())
            .max(Duration::from_millis(50));
        client.execute("qmp_capabilities", None, caps_timeout)?;
        Ok(client)
    }

    /// Executes a QMP command and returns the `return` value, skipping async events.
    pub fn execute(
        &mut self,
        command: &str,
        arguments: Option<Value>,
        timeout: Duration,
    ) -> Result<Value, XtaskError> {
        let deadline = Instant::now() + timeout;
        let mut req = Value::object();
        req.set("execute", command);
        if let Some(args) = arguments {
            req.set("arguments", args);
        }
        let line = format!("{req}\n");
        self.writer
            .set_write_timeout(Some(timeout))
            .map_err(|e| XtaskError::io("qmp set_write_timeout", e))?;
        self.writer
            .write_all(line.as_bytes())
            .map_err(|e| XtaskError::io("qmp write", e))?;
        self.writer
            .flush()
            .map_err(|e| XtaskError::io("qmp flush", e))?;

        loop {
            let msg = self.read_json_line(deadline)?;
            if let Some(ret) = msg.get("return") {
                return Ok(ret.clone());
            }
            if let Some(err) = msg.get("error") {
                let class = err
                    .get("class")
                    .and_then(Value::as_str)
                    .unwrap_or("GenericError");
                let desc = err
                    .get("desc")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown error");
                return Err(XtaskError::Process {
                    program: "qmp".to_string(),
                    reason: format!("{command} failed ({class}): {desc}"),
                });
            }
            if msg.get("event").is_some() {
                continue;
            }
            return Err(XtaskError::Process {
                program: "qmp".to_string(),
                reason: format!("unexpected QMP reply to {command}: {msg}"),
            });
        }
    }

    /// Captures a framebuffer screenshot to `output_path` (PNG or raw P6 PPM).
    pub fn screendump(&mut self, output_path: &Path, timeout: Duration) -> Result<(), XtaskError> {
        let abs_output = if output_path.is_absolute() {
            output_path.to_path_buf()
        } else {
            env::current_dir()
                .map_err(|e| XtaskError::io("current_dir", e))?
                .join(output_path)
        };
        if let Some(parent) = abs_output.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| XtaskError::io(parent.display().to_string(), e))?;
        }

        let want_png = abs_output
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("png"));

        if want_png {
            let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
            let tmp_ppm =
                abs_output.with_extension(format!("tmp-{}-{seq}.ppm", std::process::id()));
            let mut args = Value::object();
            args.set("filename", tmp_ppm.display().to_string());
            let dump_res = self.execute("screendump", Some(args), timeout);
            if let Err(err) = dump_res {
                let _ = fs::remove_file(&tmp_ppm);
                return Err(err);
            }
            let ppm_bytes =
                fs::read(&tmp_ppm).map_err(|e| XtaskError::io(tmp_ppm.display().to_string(), e));
            let _ = fs::remove_file(&tmp_ppm);
            let ppm_bytes = ppm_bytes?;
            let png_bytes = ppm_to_png(&ppm_bytes)?;
            fs::write(&abs_output, &png_bytes)
                .map_err(|e| XtaskError::io(abs_output.display().to_string(), e))?;
        } else {
            let mut args = Value::object();
            args.set("filename", abs_output.display().to_string());
            self.execute("screendump", Some(args), timeout)?;
            let data = fs::read(&abs_output)
                .map_err(|e| XtaskError::io(abs_output.display().to_string(), e))?;
            validate_screenshot_bytes(&data)?;
        }
        Ok(())
    }

    /// Sends parsed keyboard events through QMP `input-send-event`.
    pub fn send_keys(&mut self, spec: &str, timeout: Duration) -> Result<(), XtaskError> {
        let strokes = parse_key_spec(spec)?;
        let deadline = Instant::now() + timeout;
        for stroke in strokes {
            let mut events = Vec::with_capacity(stroke.qcodes.len() * 2);
            for code in &stroke.qcodes {
                events.push(qmp_key_event(code, true));
            }
            for code in stroke.qcodes.iter().rev() {
                events.push(qmp_key_event(code, false));
            }
            let mut args = Value::object();
            args.set("events", Value::Array(events));
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(XtaskError::Process {
                    program: "qmp".to_string(),
                    reason: "timed out sending key events".to_string(),
                });
            }
            self.execute("input-send-event", Some(args), remaining)?;
        }
        Ok(())
    }

    /// Moves the absolute pointer to `point` and clicks the left mouse button via QMP.
    pub fn click(
        &mut self,
        point: ClickPoint,
        screen_width: u32,
        screen_height: u32,
        timeout: Duration,
    ) -> Result<(), XtaskError> {
        let (abs_x, abs_y) = scale_click_to_abs(point, screen_width, screen_height)?;
        let press_events = vec![
            qmp_abs_event("x", abs_x),
            qmp_abs_event("y", abs_y),
            qmp_btn_event("left", true),
        ];
        let mut press_args = Value::object();
        press_args.set("events", Value::Array(press_events));
        self.execute("input-send-event", Some(press_args), timeout)?;

        thread::sleep(Duration::from_millis(20));

        let release_events = vec![qmp_btn_event("left", false)];
        let mut release_args = Value::object();
        release_args.set("events", Value::Array(release_events));
        self.execute("input-send-event", Some(release_args), timeout)?;
        Ok(())
    }

    /// Requests immediate QEMU termination via QMP `quit`.
    pub fn quit(&mut self, timeout: Duration) -> Result<(), XtaskError> {
        self.execute("quit", None, timeout)?;
        Ok(())
    }

    fn read_json_line(&mut self, deadline: Instant) -> Result<Value, XtaskError> {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(XtaskError::Process {
                program: "qmp".to_string(),
                reason: "timed out waiting for QMP response".to_string(),
            });
        }
        self.reader
            .get_ref()
            .set_read_timeout(Some(remaining))
            .map_err(|e| XtaskError::io("qmp set_read_timeout", e))?;

        let mut buf = Vec::new();
        loop {
            let available = self.reader.fill_buf().map_err(|e| XtaskError::Process {
                program: "qmp".to_string(),
                reason: format!("failed reading QMP response: {e}"),
            })?;
            if available.is_empty() {
                return Err(XtaskError::Process {
                    program: "qmp".to_string(),
                    reason: "QMP connection closed unexpectedly".to_string(),
                });
            }
            if let Some(pos) = available.iter().position(|&b| b == b'\n') {
                let take = pos + 1;
                if buf.len().saturating_add(take) > MAX_QMP_LINE_BYTES {
                    return Err(XtaskError::Process {
                        program: "qmp".to_string(),
                        reason: "QMP response line exceeded 1 MiB limit".to_string(),
                    });
                }
                buf.extend_from_slice(&available[..take]);
                self.reader.consume(take);
                break;
            }
            let len = available.len();
            if buf.len().saturating_add(len) > MAX_QMP_LINE_BYTES {
                return Err(XtaskError::Process {
                    program: "qmp".to_string(),
                    reason: "QMP response line exceeded 1 MiB limit".to_string(),
                });
            }
            buf.extend_from_slice(available);
            self.reader.consume(len);
        }

        let text = std::str::from_utf8(&buf).map_err(|_| XtaskError::Process {
            program: "qmp".to_string(),
            reason: "QMP response was not valid UTF-8".to_string(),
        })?;
        json::parse(text.trim()).map_err(|e| XtaskError::Process {
            program: "qmp".to_string(),
            reason: format!("invalid QMP JSON: {e}"),
        })
    }
}

fn qmp_key_event(qcode: &str, down: bool) -> Value {
    let mut key = Value::object();
    key.set("type", "qcode");
    key.set("data", qcode);
    let mut data = Value::object();
    data.set("key", key);
    data.set("down", down);
    let mut event = Value::object();
    event.set("type", "key");
    event.set("data", data);
    event
}

fn qmp_abs_event(axis: &str, value: i64) -> Value {
    let mut data = Value::object();
    data.set("axis", axis);
    data.set("value", value);
    let mut event = Value::object();
    event.set("type", "abs");
    event.set("data", data);
    event
}

fn qmp_btn_event(button: &str, down: bool) -> Value {
    let mut data = Value::object();
    data.set("button", button);
    data.set("down", down);
    let mut event = Value::object();
    event.set("type", "btn");
    event.set("data", data);
    event
}

/// Scales pixel coordinates into QEMU USB tablet absolute space (`0..=32767`).
pub fn scale_click_to_abs(
    point: ClickPoint,
    screen_width: u32,
    screen_height: u32,
) -> Result<(i64, i64), XtaskError> {
    if screen_width == 0 || screen_height == 0 {
        return Err(XtaskError::config(
            "click",
            "screen dimensions must be greater than zero",
        ));
    }
    let max_x = u64::from(screen_width.saturating_sub(1)).max(1);
    let max_y = u64::from(screen_height.saturating_sub(1)).max(1);
    let clamped_x = u64::from(point.x.min(screen_width.saturating_sub(1)));
    let clamped_y = u64::from(point.y.min(screen_height.saturating_sub(1)));
    let abs_x = ((clamped_x * (QMP_ABS_MAX as u64)) / max_x) as i64;
    let abs_y = ((clamped_y * (QMP_ABS_MAX as u64)) / max_y) as i64;
    Ok((abs_x, abs_y))
}

/// Parses a `--keys` specification into QMP key strokes.
///
/// Whitespace separates tokens. Each token may be a `+`-joined chord such as
/// `ctrl+c`, a named QEMU qcode such as `ret`, `esc`, `tab`, `spc`, `up`,
/// `f1`, or plain ASCII text expanded character by character.
pub fn parse_key_spec(spec: &str) -> Result<Vec<KeyStroke>, XtaskError> {
    if spec.is_empty() {
        return Err(XtaskError::config(
            "keys",
            "key specification cannot be empty",
        ));
    }
    let mut strokes = Vec::new();
    for token in spec.split_whitespace() {
        if token.contains('+') && token.len() > 1 {
            let mut qcodes = Vec::new();
            for part in token.split('+') {
                if part.is_empty() {
                    return Err(XtaskError::config(
                        "keys",
                        format!("invalid key chord '{token}'"),
                    ));
                }
                let qcode = named_qcode(part).ok_or_else(|| {
                    XtaskError::config("keys", format!("unknown key name '{part}' in '{token}'"))
                })?;
                qcodes.push(qcode.to_string());
            }
            strokes.push(KeyStroke { qcodes });
        } else if let Some(qcode) = named_qcode(token) {
            strokes.push(KeyStroke {
                qcodes: vec![qcode.to_string()],
            });
        } else {
            for ch in token.chars() {
                strokes.push(char_to_stroke(ch)?);
            }
        }
    }
    if strokes.is_empty() {
        return Err(XtaskError::config(
            "keys",
            "key specification cannot be empty",
        ));
    }
    Ok(strokes)
}

fn named_qcode(name: &str) -> Option<&'static str> {
    if name.len() == 1 {
        let b = name.as_bytes()[0];
        if b.is_ascii_lowercase() || b.is_ascii_digit() {
            return match b {
                b'a' => Some("a"),
                b'b' => Some("b"),
                b'c' => Some("c"),
                b'd' => Some("d"),
                b'e' => Some("e"),
                b'f' => Some("f"),
                b'g' => Some("g"),
                b'h' => Some("h"),
                b'i' => Some("i"),
                b'j' => Some("j"),
                b'k' => Some("k"),
                b'l' => Some("l"),
                b'm' => Some("m"),
                b'n' => Some("n"),
                b'o' => Some("o"),
                b'p' => Some("p"),
                b'q' => Some("q"),
                b'r' => Some("r"),
                b's' => Some("s"),
                b't' => Some("t"),
                b'u' => Some("u"),
                b'v' => Some("v"),
                b'w' => Some("w"),
                b'x' => Some("x"),
                b'y' => Some("y"),
                b'z' => Some("z"),
                b'0' => Some("0"),
                b'1' => Some("1"),
                b'2' => Some("2"),
                b'3' => Some("3"),
                b'4' => Some("4"),
                b'5' => Some("5"),
                b'6' => Some("6"),
                b'7' => Some("7"),
                b'8' => Some("8"),
                b'9' => Some("9"),
                _ => None,
            };
        }
    }
    match name.to_ascii_lowercase().as_str() {
        "ret" | "enter" | "return" => Some("ret"),
        "esc" | "escape" => Some("esc"),
        "tab" => Some("tab"),
        "spc" | "space" => Some("spc"),
        "backspace" | "bs" => Some("backspace"),
        "delete" | "del" => Some("delete"),
        "insert" | "ins" => Some("insert"),
        "home" => Some("home"),
        "end" => Some("end"),
        "pgup" | "pageup" => Some("pgup"),
        "pgdn" | "pagedown" => Some("pgdn"),
        "up" => Some("up"),
        "down" => Some("down"),
        "left" => Some("left"),
        "right" => Some("right"),
        "ctrl" | "lctrl" => Some("ctrl"),
        "rctrl" | "ctrl_r" => Some("ctrl_r"),
        "shift" | "lshift" => Some("shift"),
        "rshift" | "shift_r" => Some("shift_r"),
        "alt" | "lalt" => Some("alt"),
        "ralt" | "alt_r" => Some("alt_r"),
        "meta" | "super" | "meta_l" => Some("meta_l"),
        "minus" => Some("minus"),
        "equal" => Some("equal"),
        "slash" => Some("slash"),
        "dot" => Some("dot"),
        "comma" => Some("comma"),
        "semicolon" => Some("semicolon"),
        "f1" => Some("f1"),
        "f2" => Some("f2"),
        "f3" => Some("f3"),
        "f4" => Some("f4"),
        "f5" => Some("f5"),
        "f6" => Some("f6"),
        "f7" => Some("f7"),
        "f8" => Some("f8"),
        "f9" => Some("f9"),
        "f10" => Some("f10"),
        "f11" => Some("f11"),
        "f12" => Some("f12"),
        _ => None,
    }
}

fn char_to_stroke(ch: char) -> Result<KeyStroke, XtaskError> {
    let (shifted, qcode) = match ch {
        'a'..='z' | '0'..='9' => {
            let mut s = [0u8; 1];
            s[0] = ch as u8;
            let name = std::str::from_utf8(&s).unwrap_or("");
            (false, named_qcode(name).unwrap_or("a"))
        }
        'A'..='Z' => {
            let lower = ch.to_ascii_lowercase();
            let mut s = [0u8; 1];
            s[0] = lower as u8;
            let name = std::str::from_utf8(&s).unwrap_or("");
            (true, named_qcode(name).unwrap_or("a"))
        }
        ' ' => (false, "spc"),
        '\n' | '\r' => (false, "ret"),
        '\t' => (false, "tab"),
        '-' => (false, "minus"),
        '_' => (true, "minus"),
        '=' => (false, "equal"),
        '+' => (true, "equal"),
        '[' => (false, "bracket_left"),
        '{' => (true, "bracket_left"),
        ']' => (false, "bracket_right"),
        '}' => (true, "bracket_right"),
        '\\' => (false, "backslash"),
        '|' => (true, "backslash"),
        ';' => (false, "semicolon"),
        ':' => (true, "semicolon"),
        '\'' => (false, "apostrophe"),
        '"' => (true, "apostrophe"),
        '`' => (false, "grave_accent"),
        '~' => (true, "grave_accent"),
        ',' => (false, "comma"),
        '<' => (true, "comma"),
        '.' => (false, "dot"),
        '>' => (true, "dot"),
        '/' => (false, "slash"),
        '?' => (true, "slash"),
        '!' => (true, "1"),
        '@' => (true, "2"),
        '#' => (true, "3"),
        '$' => (true, "4"),
        '%' => (true, "5"),
        '^' => (true, "6"),
        '&' => (true, "7"),
        '*' => (true, "8"),
        '(' => (true, "9"),
        ')' => (true, "0"),
        other => {
            return Err(XtaskError::config(
                "keys",
                format!("unsupported character '{other}' in key sequence"),
            ));
        }
    };
    let qcodes = if shifted {
        vec!["shift".to_string(), qcode.to_string()]
    } else {
        vec![qcode.to_string()]
    };
    Ok(KeyStroke { qcodes })
}

/// Parses a binary P6 PPM image into `(width, height, rgb_pixels)`.
pub fn parse_ppm_p6(data: &[u8]) -> Result<(u32, u32, &[u8]), XtaskError> {
    let mut pos = 0usize;
    let magic = next_ppm_token(data, &mut pos)?;
    if magic != b"P6" {
        return Err(XtaskError::Message {
            subject: "screenshot".to_string(),
            reason: "expected P6 binary PPM header from QMP screendump".to_string(),
        });
    }
    let width = parse_ppm_u32(next_ppm_token(data, &mut pos)?)?;
    let height = parse_ppm_u32(next_ppm_token(data, &mut pos)?)?;
    let maxval = parse_ppm_u32(next_ppm_token(data, &mut pos)?)?;
    if width == 0 || height == 0 || width > MAX_IMAGE_DIM || height > MAX_IMAGE_DIM {
        return Err(XtaskError::Message {
            subject: "screenshot".to_string(),
            reason: format!("invalid PPM dimensions {width}x{height}"),
        });
    }
    if maxval != 255 {
        return Err(XtaskError::Message {
            subject: "screenshot".to_string(),
            reason: format!("unsupported PPM maxval {maxval}, expected 255"),
        });
    }
    if pos >= data.len() || !data[pos].is_ascii_whitespace() {
        return Err(XtaskError::Message {
            subject: "screenshot".to_string(),
            reason: "missing separator byte after PPM header".to_string(),
        });
    }
    pos += 1;

    let expected_bytes = (width as usize)
        .checked_mul(height as usize)
        .and_then(|px| px.checked_mul(3))
        .ok_or_else(|| XtaskError::Message {
            subject: "screenshot".to_string(),
            reason: "PPM image size overflow".to_string(),
        })?;
    let pixels = &data[pos..];
    if pixels.len() < expected_bytes {
        return Err(XtaskError::Message {
            subject: "screenshot".to_string(),
            reason: format!(
                "truncated PPM data: got {} bytes, expected {expected_bytes}",
                pixels.len()
            ),
        });
    }
    Ok((width, height, &pixels[..expected_bytes]))
}

fn next_ppm_token<'a>(data: &'a [u8], pos: &mut usize) -> Result<&'a [u8], XtaskError> {
    loop {
        while *pos < data.len() && data[*pos].is_ascii_whitespace() {
            *pos += 1;
        }
        if *pos < data.len() && data[*pos] == b'#' {
            while *pos < data.len() && data[*pos] != b'\n' {
                *pos += 1;
            }
            continue;
        }
        break;
    }
    let start = *pos;
    while *pos < data.len() && !data[*pos].is_ascii_whitespace() && data[*pos] != b'#' {
        *pos += 1;
    }
    if *pos == start {
        return Err(XtaskError::Message {
            subject: "screenshot".to_string(),
            reason: "unexpected end of PPM header".to_string(),
        });
    }
    Ok(&data[start..*pos])
}

fn parse_ppm_u32(token: &[u8]) -> Result<u32, XtaskError> {
    let text = std::str::from_utf8(token).map_err(|_| XtaskError::Message {
        subject: "screenshot".to_string(),
        reason: "non-UTF-8 token in PPM header".to_string(),
    })?;
    text.parse::<u32>().map_err(|_| XtaskError::Message {
        subject: "screenshot".to_string(),
        reason: format!("invalid integer '{text}' in PPM header"),
    })
}

/// Converts a P6 PPM framebuffer dump into a valid 8-bit RGB PNG without external crates.
pub fn ppm_to_png(ppm: &[u8]) -> Result<Vec<u8>, XtaskError> {
    let (width, height, rgb) = parse_ppm_p6(ppm)?;
    let row_bytes = (width as usize)
        .checked_mul(3)
        .ok_or_else(|| XtaskError::Message {
            subject: "screenshot".to_string(),
            reason: "PNG row size overflow".to_string(),
        })?;
    let raw_row_len = row_bytes
        .checked_add(1)
        .ok_or_else(|| XtaskError::Message {
            subject: "screenshot".to_string(),
            reason: "PNG scanline size overflow".to_string(),
        })?;
    let raw_len = raw_row_len
        .checked_mul(height as usize)
        .ok_or_else(|| XtaskError::Message {
            subject: "screenshot".to_string(),
            reason: "PNG scanline buffer overflow".to_string(),
        })?;

    let mut raw = Vec::with_capacity(raw_len);
    for row in 0..(height as usize) {
        raw.push(0u8); // Filter type 0 (None).
        let start = row * row_bytes;
        raw.extend_from_slice(&rgb[start..start + row_bytes]);
    }

    // Wrap raw scanlines in an RFC 1950 zlib stream using uncompressed deflate blocks.
    let block_count = raw.len().div_ceil(65_535).max(1);
    let mut zlib = Vec::with_capacity(2 + raw.len() + block_count * 5 + 4);
    zlib.push(0x78); // CMF: deflate, 32 KiB window.
    zlib.push(0x01); // FLG: no dict, fastest level, FCHECK valid (0x7801 % 31 == 0).

    let mut offset = 0usize;
    while offset < raw.len() {
        let chunk_len = (raw.len() - offset).min(65_535);
        let is_final = offset + chunk_len == raw.len();
        zlib.push(if is_final { 0x01 } else { 0x00 });
        let len_u16 = chunk_len as u16;
        zlib.extend_from_slice(&len_u16.to_le_bytes());
        zlib.extend_from_slice(&(!len_u16).to_le_bytes());
        zlib.extend_from_slice(&raw[offset..offset + chunk_len]);
        offset += chunk_len;
    }
    let adler = adler32(&raw);
    zlib.extend_from_slice(&adler.to_be_bytes());

    let mut png = Vec::with_capacity(8 + 25 + 12 + zlib.len() + 12);
    png.extend_from_slice(&[137, 80, 78, 71, 13, 10, 26, 10]);

    let mut ihdr = [0u8; 13];
    ihdr[0..4].copy_from_slice(&width.to_be_bytes());
    ihdr[4..8].copy_from_slice(&height.to_be_bytes());
    ihdr[8] = 8; // Bit depth 8.
    ihdr[9] = 2; // Color type 2 (Truecolor RGB).
    ihdr[10] = 0; // Compression 0 (deflate).
    ihdr[11] = 0; // Filter method 0.
    ihdr[12] = 0; // No interlace.
    write_png_chunk(&mut png, b"IHDR", &ihdr);
    write_png_chunk(&mut png, b"IDAT", &zlib);
    write_png_chunk(&mut png, b"IEND", &[]);
    Ok(png)
}

fn write_png_chunk(out: &mut Vec<u8>, chunk_type: &[u8; 4], data: &[u8]) {
    let len = data.len() as u32;
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(chunk_type);
    out.extend_from_slice(data);
    let crc = crc32_two(chunk_type, data);
    out.extend_from_slice(&crc.to_be_bytes());
}

fn adler32(data: &[u8]) -> u32 {
    const MOD_ADLER: u32 = 65_521;
    let mut a: u32 = 1;
    let mut b: u32 = 0;
    for &byte in data {
        a = (a + u32::from(byte)) % MOD_ADLER;
        b = (b + a) % MOD_ADLER;
    }
    (b << 16) | a
}

fn crc32_two(first: &[u8], second: &[u8]) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    for &byte in first.iter().chain(second.iter()) {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

/// Validates PNG or P6 PPM screenshot bytes and returns `(width, height)`.
pub fn validate_screenshot_bytes(data: &[u8]) -> Result<(u32, u32), XtaskError> {
    const PNG_SIG: &[u8; 8] = &[137, 80, 78, 71, 13, 10, 26, 10];
    if data.starts_with(PNG_SIG) {
        if data.len() < 33 {
            return Err(XtaskError::Message {
                subject: "screenshot".to_string(),
                reason: "PNG file is truncated".to_string(),
            });
        }
        let ihdr_len = u32::from_be_bytes([data[8], data[9], data[10], data[11]]);
        if ihdr_len != 13 || &data[12..16] != b"IHDR" {
            return Err(XtaskError::Message {
                subject: "screenshot".to_string(),
                reason: "PNG missing valid IHDR chunk".to_string(),
            });
        }
        let expected_crc = crc32_two(&data[12..16], &data[16..29]);
        let stored_crc = u32::from_be_bytes([data[29], data[30], data[31], data[32]]);
        if expected_crc != stored_crc {
            return Err(XtaskError::Message {
                subject: "screenshot".to_string(),
                reason: "PNG IHDR CRC mismatch".to_string(),
            });
        }
        let width = u32::from_be_bytes([data[16], data[17], data[18], data[19]]);
        let height = u32::from_be_bytes([data[20], data[21], data[22], data[23]]);
        if width == 0 || height == 0 || width > MAX_IMAGE_DIM || height > MAX_IMAGE_DIM {
            return Err(XtaskError::Message {
                subject: "screenshot".to_string(),
                reason: format!("invalid PNG dimensions {width}x{height}"),
            });
        }
        if !data.windows(4).any(|w| w == b"IDAT") || !data.windows(4).any(|w| w == b"IEND") {
            return Err(XtaskError::Message {
                subject: "screenshot".to_string(),
                reason: "PNG missing IDAT or IEND chunk".to_string(),
            });
        }
        return Ok((width, height));
    }
    let (w, h, _) = parse_ppm_p6(data)?;
    Ok((w, h))
}

struct SerialState {
    buf: Vec<u8>,
    eof: bool,
}

/// Managed emulator or child process session with piped serial I/O, expect matcher and QMP access.
pub struct QemuSession {
    child: Child,
    stdin: Option<ChildStdin>,
    serial_shared: Arc<(Mutex<SerialState>, Condvar)>,
    stderr_shared: Arc<Mutex<Vec<u8>>>,
    stdout_thread: Option<JoinHandle<()>>,
    stderr_thread: Option<JoinHandle<()>>,
    cursor: usize,
    qmp_socket: Option<PathBuf>,
    owns_qmp_socket: bool,
    program_label: String,
}

impl QemuSession {
    /// Spawns QEMU from a [`QemuLaunchConfig`] with piped serial console I/O.
    pub fn spawn_qemu(
        cfg: &QemuLaunchConfig,
        serial_log_path: Option<&Path>,
        echo_stdout: bool,
        owns_qmp_socket: bool,
    ) -> Result<Self, XtaskError> {
        let mut cmd = ProcessCommand::new(&cfg.qemu_bin);
        cmd.args(build_qemu_args(cfg));
        Self::spawn_command(
            cmd,
            "qemu-pi4",
            cfg.qmp_socket.clone(),
            owns_qmp_socket,
            serial_log_path,
            echo_stdout,
        )
    }

    /// Spawns any command with piped stdin/stdout/stderr for serial expect and watchdog control.
    pub fn spawn_command(
        mut cmd: ProcessCommand,
        program_label: impl Into<String>,
        qmp_socket: Option<PathBuf>,
        owns_qmp_socket: bool,
        serial_log_path: Option<&Path>,
        echo_stdout: bool,
    ) -> Result<Self, XtaskError> {
        let label = program_label.into();
        let log_file = match serial_log_path {
            Some(path) => {
                if let Some(parent) = path.parent() {
                    fs::create_dir_all(parent)
                        .map_err(|e| XtaskError::io(parent.display().to_string(), e))?;
                }
                Some(
                    File::create(path)
                        .map_err(|e| XtaskError::io(path.display().to_string(), e))?,
                )
            }
            None => None,
        };

        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let mut child = cmd.spawn().map_err(|e| XtaskError::Process {
            program: label.clone(),
            reason: format!("failed to spawn process: {e}"),
        })?;

        let stdin = child.stdin.take();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();

        let serial_shared = Arc::new((
            Mutex::new(SerialState {
                buf: Vec::new(),
                eof: false,
            }),
            Condvar::new(),
        ));
        let stderr_shared = Arc::new(Mutex::new(Vec::new()));

        let stdout_thread = stdout.map(|mut reader| {
            let shared = Arc::clone(&serial_shared);
            let mut log_file = log_file;
            thread::spawn(move || {
                let mut chunk = [0u8; 1024];
                loop {
                    match reader.read(&mut chunk) {
                        Ok(0) | Err(_) => {
                            if let Ok(mut guard) = shared.0.lock() {
                                guard.eof = true;
                                shared.1.notify_all();
                            }
                            break;
                        }
                        Ok(n) => {
                            let bytes = &chunk[..n];
                            if let Some(ref mut f) = log_file {
                                let _ = f.write_all(bytes);
                                let _ = f.flush();
                            }
                            if echo_stdout {
                                let mut out = std::io::stdout().lock();
                                let _ = out.write_all(bytes);
                                let _ = out.flush();
                            }
                            if let Ok(mut guard) = shared.0.lock() {
                                let avail = MAX_LOG_BYTES.saturating_sub(guard.buf.len());
                                if avail > 0 {
                                    let take = n.min(avail);
                                    guard.buf.extend_from_slice(&bytes[..take]);
                                }
                                shared.1.notify_all();
                            }
                        }
                    }
                }
            })
        });

        let stderr_thread = stderr.map(|mut reader| {
            let shared = Arc::clone(&stderr_shared);
            thread::spawn(move || {
                let mut chunk = [0u8; 1024];
                loop {
                    match reader.read(&mut chunk) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            if let Ok(mut guard) = shared.lock() {
                                let avail = MAX_LOG_BYTES.saturating_sub(guard.len());
                                if avail > 0 {
                                    let take = n.min(avail);
                                    guard.extend_from_slice(&chunk[..take]);
                                }
                            }
                        }
                    }
                }
            })
        });

        Ok(Self {
            child,
            stdin,
            serial_shared,
            stderr_shared,
            stdout_thread,
            stderr_thread,
            cursor: 0,
            qmp_socket,
            owns_qmp_socket,
            program_label: label,
        })
    }

    /// Waits for `needle` to appear in the serial stream after the current read cursor.
    pub fn wait_for(&mut self, needle: &str, timeout: Duration) -> Result<String, XtaskError> {
        let (_, matched) = self.wait_for_any(&[needle], timeout)?;
        Ok(matched)
    }

    /// Waits for any of `needles` to appear in the serial stream after the current read cursor.
    ///
    /// Returns the matching needle index and the serial text captured up to the end of that match.
    pub fn wait_for_any(
        &mut self,
        needles: &[&str],
        timeout: Duration,
    ) -> Result<(usize, String), XtaskError> {
        if needles.is_empty() {
            return Err(XtaskError::config(
                "wait_for_any",
                "at least one search marker is required",
            ));
        }
        let deadline = Instant::now() + timeout;
        let (lock, cvar) = &*self.serial_shared;
        let mut guard = lock.lock().map_err(|_| XtaskError::Process {
            program: self.program_label.clone(),
            reason: "serial buffer lock poisoned".to_string(),
        })?;

        loop {
            let start = self.cursor.min(guard.buf.len());
            let slice = &guard.buf[start..];
            if let Some((idx, end_rel)) = find_first_needle(slice, needles) {
                let matched = String::from_utf8_lossy(&slice[..end_rel]).into_owned();
                self.cursor = start + end_rel;
                return Ok((idx, matched));
            }
            if guard.eof {
                let tail = tail_preview(&guard.buf, 400);
                drop(guard);
                let err_tail = self.stderr_tail(300);
                let mut reason = format!(
                    "serial stream closed before seeing {}",
                    format_needles(needles)
                );
                if !tail.is_empty() {
                    reason.push_str(&format!(" (serial tail: {tail})"));
                }
                if !err_tail.is_empty() {
                    reason.push_str(&format!(" (stderr: {err_tail})"));
                }
                return Err(XtaskError::Process {
                    program: self.program_label.clone(),
                    reason,
                });
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                let tail = tail_preview(&guard.buf, 400);
                drop(guard);
                let err_tail = self.stderr_tail(300);
                let mut reason = format!(
                    "timed out after {:.1}s waiting for {}",
                    timeout.as_secs_f64(),
                    format_needles(needles)
                );
                if !tail.is_empty() {
                    reason.push_str(&format!(" (serial tail: {tail})"));
                }
                if !err_tail.is_empty() {
                    reason.push_str(&format!(" (stderr: {err_tail})"));
                }
                return Err(XtaskError::Process {
                    program: self.program_label.clone(),
                    reason,
                });
            }
            let wait_step = remaining.min(Duration::from_millis(100));
            let (new_guard, _) =
                cvar.wait_timeout(guard, wait_step)
                    .map_err(|_| XtaskError::Process {
                        program: self.program_label.clone(),
                        reason: "serial condition variable poisoned".to_string(),
                    })?;
            guard = new_guard;
        }
    }

    /// Writes raw bytes to the guest serial stdin and flushes immediately.
    pub fn write_bytes(&mut self, data: &[u8]) -> Result<(), XtaskError> {
        let Some(ref mut stdin) = self.stdin else {
            return Err(XtaskError::Process {
                program: self.program_label.clone(),
                reason: "serial stdin is closed".to_string(),
            });
        };
        stdin
            .write_all(data)
            .map_err(|e| XtaskError::io("serial write", e))?;
        stdin.flush().map_err(|e| XtaskError::io("serial flush", e))
    }

    /// Writes a line terminated by `\n` to the guest serial stdin, paced to avoid PL011 RX FIFO overruns.
    pub fn send_line(&mut self, line: &str) -> Result<(), XtaskError> {
        let mut bytes = Vec::with_capacity(line.len() + 1);
        bytes.extend_from_slice(line.as_bytes());
        bytes.push(b'\n');
        if bytes.len() <= 16 {
            return self.write_bytes(&bytes);
        }
        for chunk in bytes.chunks(12) {
            self.write_bytes(chunk)?;
            thread::sleep(Duration::from_millis(8));
        }
        Ok(())
    }

    /// Closes guest serial stdin (sending EOF).
    pub fn close_stdin(&mut self) {
        self.stdin.take();
    }

    /// Connects a [`QmpClient`] to this session's QMP socket.
    ///
    /// Polls child process exit between connection retries so early emulator
    /// failures report the exit status, serial tail and stderr immediately.
    pub fn connect_qmp(&mut self, timeout: Duration) -> Result<QmpClient, XtaskError> {
        let Some(sock) = self.qmp_socket.clone() else {
            return Err(XtaskError::config(
                "qmp",
                "session was started without a QMP socket",
            ));
        };
        let result = QmpClient::connect_with_check(&sock, timeout, || {
            if let Some(status) = self.try_wait()? {
                return Err(self.early_exit_qmp_error(&sock, status));
            }
            Ok(())
        });
        match result {
            Ok(client) => Ok(client),
            Err(err) => {
                if let Some(status) = self.try_wait()? {
                    return Err(self.early_exit_qmp_error(&sock, status));
                }
                Err(err)
            }
        }
    }

    fn early_exit_qmp_error(&mut self, sock: &Path, status: ExitStatus) -> XtaskError {
        self.join_readers();
        let tail = self.serial_tail(400);
        let err_tail = self.stderr_tail(300);
        let mut reason = format!(
            "exited with {status} before QMP socket {} became ready",
            sock.display()
        );
        if !tail.is_empty() {
            reason.push_str(&format!(" (serial tail: {tail})"));
        }
        if !err_tail.is_empty() {
            reason.push_str(&format!(" (stderr: {err_tail})"));
        }
        XtaskError::Process {
            program: self.program_label.clone(),
            reason,
        }
    }

    /// Returns all serial bytes captured so far as lossy UTF-8.
    pub fn serial_log(&self) -> String {
        self.serial_shared
            .0
            .lock()
            .map(|g| String::from_utf8_lossy(&g.buf).into_owned())
            .unwrap_or_default()
    }

    /// Returns all stderr bytes captured so far as lossy UTF-8.
    pub fn stderr_log(&self) -> String {
        self.stderr_shared
            .lock()
            .map(|g| String::from_utf8_lossy(&g).into_owned())
            .unwrap_or_default()
    }

    fn serial_tail(&self, max_chars: usize) -> String {
        self.serial_shared
            .0
            .lock()
            .map(|g| tail_preview(&g.buf, max_chars))
            .unwrap_or_default()
    }

    fn stderr_tail(&self, max_chars: usize) -> String {
        self.stderr_shared
            .lock()
            .map(|g| tail_preview(&g, max_chars))
            .unwrap_or_default()
    }

    /// Checks whether the child process has exited without blocking.
    pub fn try_wait(&mut self) -> Result<Option<ExitStatus>, XtaskError> {
        self.child
            .try_wait()
            .map_err(|e| XtaskError::io("try_wait", e))
    }

    /// Waits for the child process to exit within `timeout`, killing it if exceeded.
    pub fn wait_exit(&mut self, timeout: Duration) -> Result<ExitStatus, XtaskError> {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(status) = self.try_wait()? {
                self.join_readers();
                return Ok(status);
            }
            if Instant::now() >= deadline {
                let _ = self.kill_and_reap();
                return Err(XtaskError::Process {
                    program: self.program_label.clone(),
                    reason: format!(
                        "process exceeded {:.1}s timeout and was terminated",
                        timeout.as_secs_f64()
                    ),
                });
            }
            thread::sleep(Duration::from_millis(25));
        }
    }

    /// Attempts graceful QMP `quit` if configured, then kills and reaps the child.
    pub fn shutdown_or_kill(&mut self, grace: Duration) -> Result<Option<ExitStatus>, XtaskError> {
        if let Some(status) = self.try_wait()? {
            self.join_readers();
            return Ok(Some(status));
        }
        if let Some(ref sock) = self.qmp_socket
            && sock.exists()
            && let Ok(mut qmp) = QmpClient::connect(sock, grace.min(Duration::from_secs(2)))
        {
            let _ = qmp.quit(grace.min(Duration::from_secs(2)));
            let deadline = Instant::now() + grace;
            while Instant::now() < deadline {
                if let Some(status) = self.try_wait()? {
                    self.join_readers();
                    return Ok(Some(status));
                }
                thread::sleep(Duration::from_millis(25));
            }
        }
        let status = self.kill_and_reap()?;
        Ok(Some(status))
    }

    /// Forcefully kills and reaps the child process.
    pub fn kill_and_reap(&mut self) -> Result<ExitStatus, XtaskError> {
        self.stdin.take();
        if let Some(status) = self.try_wait()? {
            self.join_readers();
            return Ok(status);
        }
        let _ = self.child.kill();
        let status = self.child.wait().map_err(|e| XtaskError::io("wait", e))?;
        self.join_readers();
        Ok(status)
    }

    fn join_readers(&mut self) {
        if let Some(handle) = self.stdout_thread.take() {
            let _ = handle.join();
        }
        if let Some(handle) = self.stderr_thread.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for QemuSession {
    fn drop(&mut self) {
        self.stdin.take();
        if self.child.try_wait().ok().flatten().is_none() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
        self.join_readers();
        if self.owns_qmp_socket
            && let Some(ref sock) = self.qmp_socket
        {
            let _ = fs::remove_file(sock);
        }
    }
}

fn find_first_needle(haystack: &[u8], needles: &[&str]) -> Option<(usize, usize)> {
    let mut best: Option<(usize, usize)> = None;
    for (idx, needle) in needles.iter().enumerate() {
        let nb = needle.as_bytes();
        if nb.is_empty() || nb.len() > haystack.len() {
            continue;
        }
        if let Some(pos) = haystack.windows(nb.len()).position(|w| w == nb) {
            let end = pos + nb.len();
            if best.is_none_or(|(_, best_end)| end < best_end) {
                best = Some((idx, end));
            }
        }
    }
    best
}

fn format_needles(needles: &[&str]) -> String {
    if needles.len() == 1 {
        format!("'{}'", needles[0])
    } else {
        let joined: Vec<String> = needles.iter().map(|n| format!("'{n}'")).collect();
        format!("any of [{}]", joined.join(", "))
    }
}

fn tail_preview(buf: &[u8], max_bytes: usize) -> String {
    let start = buf.len().saturating_sub(max_bytes);
    let raw = String::from_utf8_lossy(&buf[start..]);
    raw.replace('\r', "")
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join(" | ")
}

/// Validates required host input files and constructs a [`QemuLaunchConfig`] from [`RunOptions`].
pub fn launch_config_from_options(
    paths: &WorkspacePaths,
    opts: &RunOptions,
    qemu_bin: PathBuf,
    qmp_socket: Option<PathBuf>,
) -> Result<QemuLaunchConfig, XtaskError> {
    if !opts.kernel.is_file() {
        return Err(XtaskError::Message {
            subject: opts.kernel.display().to_string(),
            reason: "kernel image not found, run 'cargo xtask build' first".to_string(),
        });
    }
    if !opts.dtb.is_file() {
        return Err(XtaskError::Message {
            subject: opts.dtb.display().to_string(),
            reason: "device tree blob not found under third_party/firmware".to_string(),
        });
    }
    if !opts.initrd.is_file() {
        return Err(XtaskError::Message {
            subject: opts.initrd.display().to_string(),
            reason: "system ramdisk not found, run 'cargo xtask build' first".to_string(),
        });
    }

    let default_image = paths.disk_image();
    let disk_image = if opts.image.is_file() {
        Some(opts.image.clone())
    } else if opts.image != default_image {
        return Err(XtaskError::Message {
            subject: opts.image.display().to_string(),
            reason: "disk image not found, run 'cargo xtask image' first".to_string(),
        });
    } else {
        None
    };

    Ok(QemuLaunchConfig {
        qemu_bin,
        kernel: opts.kernel.clone(),
        dtb: opts.dtb.clone(),
        initrd: Some(opts.initrd.clone()),
        disk_image,
        append: opts.append.clone(),
        ssh_port: opts.ssh_port,
        usb: opts.usb,
        headless: opts.headless,
        no_reboot: false,
        qmp_socket,
        extra_args: Vec::new(),
    })
}

/// Executes `xtask run`.
pub fn execute(paths: &WorkspacePaths, opts: &RunOptions) -> Result<(), XtaskError> {
    let qemu_bin = resolve_qemu_binary()?;
    let needs_qmp = opts.qmp.is_some()
        || opts.screenshot.is_some()
        || opts.keys.is_some()
        || opts.click.is_some();
    let (qmp_socket, owns_qmp_socket) = match &opts.qmp {
        Some(path) => (Some(path.clone()), false),
        None if needs_qmp => (Some(unique_qmp_socket_path(&paths.tmp_dir(), "run")?), true),
        None => (None, false),
    };

    let cfg = launch_config_from_options(paths, opts, qemu_bin, qmp_socket.clone())?;
    let args = build_qemu_args(&cfg);

    if cfg.disk_image.is_none() {
        println!(
            "run: no disk image at {}, booting without persistent storage",
            opts.image.display()
        );
    }
    if cfg.ssh_port > 0 {
        println!(
            "run: starting {} (raspi4b, SSH forward 127.0.0.1:{} -> guest:22)",
            cfg.qemu_bin.display(),
            cfg.ssh_port
        );
    } else {
        println!("run: starting {} (raspi4b)", cfg.qemu_bin.display());
    }

    let has_qmp_actions = opts.screenshot.is_some() || opts.keys.is_some() || opts.click.is_some();
    if !has_qmp_actions && opts.timeout_secs.is_none() {
        let mut cmd = ProcessCommand::new(&cfg.qemu_bin);
        cmd.args(&args)
            .stdin(Stdio::inherit())
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit());
        let status = cmd.status().map_err(|e| XtaskError::Process {
            program: "qemu-pi4".to_string(),
            reason: format!("failed to launch emulator: {e}"),
        })?;
        if owns_qmp_socket && let Some(ref sock) = qmp_socket {
            let _ = fs::remove_file(sock);
        }
        if !status.success() {
            return Err(XtaskError::Process {
                program: "qemu-pi4".to_string(),
                reason: format!("emulator exited with status {status}"),
            });
        }
        return Ok(());
    }

    let mut session = QemuSession::spawn_qemu(&cfg, None, true, owns_qmp_socket)?;
    run_managed_session(&mut session, opts)
}

/// Drives QMP actions, screenshot capture and timeout handling for a spawned [`QemuSession`].
pub fn run_managed_session(session: &mut QemuSession, opts: &RunOptions) -> Result<(), XtaskError> {
    let has_qmp_actions = opts.screenshot.is_some() || opts.keys.is_some() || opts.click.is_some();
    let start = Instant::now();
    let configured_secs = opts.timeout_secs.unwrap_or(0);
    let deadline = opts.timeout_secs.map(|s| start + Duration::from_secs(s));

    if has_qmp_actions {
        let qmp_timeout = remaining_or_default(deadline, Duration::from_secs(15), configured_secs)?;
        let mut qmp = session.connect_qmp(qmp_timeout)?;

        if opts.screenshot.is_some() && opts.screenshot_delay_secs > 0 {
            sleep_with_watchdog(
                session,
                Duration::from_secs(opts.screenshot_delay_secs),
                deadline,
                configured_secs,
            )?;
        }

        if let Some(ref spec) = opts.keys {
            let t = remaining_or_default(deadline, Duration::from_secs(10), configured_secs)?;
            println!("run: sending QMP keys '{spec}'");
            qmp.send_keys(spec, t)?;
        }

        if let Some(point) = opts.click {
            let t = remaining_or_default(deadline, Duration::from_secs(10), configured_secs)?;
            println!("run: sending QMP click at {},{}", point.x, point.y);
            qmp.click(point, DEFAULT_SCREEN_WIDTH, DEFAULT_SCREEN_HEIGHT, t)?;
        }

        if let Some(ref shot_path) = opts.screenshot {
            if opts.keys.is_some() || opts.click.is_some() {
                sleep_with_watchdog(
                    session,
                    Duration::from_millis(250),
                    deadline,
                    configured_secs,
                )?;
            }
            let t = remaining_or_default(deadline, Duration::from_secs(15), configured_secs)?;
            qmp.screendump(shot_path, t)?;
            println!("run: saved screenshot to {}", shot_path.display());
        }

        if opts.headless && (opts.screenshot.is_some() || opts.timeout_secs.is_none()) {
            let _ = qmp.quit(Duration::from_secs(2));
            drop(qmp);
            let _ = session.shutdown_or_kill(Duration::from_secs(3));
            return Ok(());
        }
    }

    if let Some(dl) = deadline {
        let status = wait_until_deadline(session, dl, configured_secs)?;
        if !status.success() {
            return Err(XtaskError::Process {
                program: "qemu-pi4".to_string(),
                reason: format!("emulator exited with status {status}"),
            });
        }
        return Ok(());
    }

    loop {
        if let Some(status) = session.try_wait()? {
            session.join_readers();
            if !status.success() {
                return Err(XtaskError::Process {
                    program: "qemu-pi4".to_string(),
                    reason: format!("emulator exited with status {status}"),
                });
            }
            return Ok(());
        }
        thread::sleep(Duration::from_millis(50));
    }
}

fn wait_until_deadline(
    session: &mut QemuSession,
    deadline: Instant,
    configured_secs: u64,
) -> Result<ExitStatus, XtaskError> {
    loop {
        if let Some(status) = session.try_wait()? {
            session.join_readers();
            return Ok(status);
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            let _ = session.shutdown_or_kill(Duration::from_secs(2));
            return Err(XtaskError::Process {
                program: "qemu-pi4".to_string(),
                reason: format!("emulator exceeded {configured_secs}s timeout and was terminated"),
            });
        }
        thread::sleep(remaining.min(Duration::from_millis(25)));
    }
}

fn remaining_or_default(
    deadline: Option<Instant>,
    fallback: Duration,
    configured_secs: u64,
) -> Result<Duration, XtaskError> {
    match deadline {
        Some(dl) => {
            let rem = dl.saturating_duration_since(Instant::now());
            if rem.is_zero() {
                Err(XtaskError::Process {
                    program: "qemu-pi4".to_string(),
                    reason: format!(
                        "emulator exceeded {configured_secs}s timeout before QMP action completed"
                    ),
                })
            } else {
                Ok(rem.min(fallback))
            }
        }
        None => Ok(fallback),
    }
}

fn sleep_with_watchdog(
    session: &mut QemuSession,
    delay: Duration,
    deadline: Option<Instant>,
    configured_secs: u64,
) -> Result<(), XtaskError> {
    let target = Instant::now() + delay;
    while Instant::now() < target {
        if let Some(dl) = deadline
            && Instant::now() >= dl
        {
            let _ = session.shutdown_or_kill(Duration::from_secs(2));
            return Err(XtaskError::Process {
                program: "qemu-pi4".to_string(),
                reason: format!("emulator exceeded {configured_secs}s timeout during delay"),
            });
        }
        if let Some(status) = session.try_wait()? {
            return Err(XtaskError::Process {
                program: "qemu-pi4".to_string(),
                reason: format!("emulator exited early with status {status}"),
            });
        }
        let step = target
            .saturating_duration_since(Instant::now())
            .min(Duration::from_millis(50));
        thread::sleep(step);
    }
    Ok(())
}

/// Parses arguments and runs `xtask run`.
pub fn run(paths: &WorkspacePaths, args: &[String]) -> Result<(), XtaskError> {
    let opts = parse_args(paths, args)?;
    execute(paths, &opts)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_config(usb: bool) -> QemuLaunchConfig {
        QemuLaunchConfig {
            qemu_bin: PathBuf::from("/opt/ferrite/bin/qemu-pi4"),
            kernel: PathBuf::from("/target/kernel8.img"),
            dtb: PathBuf::from("/repo/third_party/firmware/bcm2711-rpi-4-b.dtb"),
            initrd: Some(PathBuf::from("/target/system.img")),
            disk_image: Some(PathBuf::from("/target/ferrite.img")),
            append: Some("panic=0".to_string()),
            ssh_port: 2222,
            usb,
            headless: true,
            no_reboot: true,
            qmp_socket: Some(PathBuf::from("/tmp/qmp.sock")),
            extra_args: Vec::new(),
        }
    }

    #[test]
    fn build_args_sd_and_loopback_forward() {
        let args = build_qemu_args(&sample_config(false));
        assert!(args.windows(2).any(|w| w == ["-M", "raspi4b"]));
        assert!(
            args.windows(2)
                .any(|w| w == ["-kernel", "/target/kernel8.img"])
        );
        assert!(
            args.windows(2)
                .any(|w| w == ["-dtb", "/repo/third_party/firmware/bcm2711-rpi-4-b.dtb"])
        );
        assert!(
            args.windows(2)
                .any(|w| w == ["-initrd", "/target/system.img"])
        );
        assert!(args.windows(2).any(|w| w == ["-append", "panic=0"]));
        assert!(args.windows(2).any(|w| w == ["-display", "none"]));
        assert!(args.windows(2).any(|w| w == ["-serial", "stdio"]));
        assert!(args.iter().any(|a| a == "-no-reboot"));
        assert!(
            args.windows(2)
                .any(|w| w == ["-nic", "user,hostfwd=tcp:127.0.0.1:2222-:22"])
        );
        assert!(
            args.windows(2)
                .any(|w| w == ["-drive", "if=sd,format=raw,file=/target/ferrite.img"])
        );
        assert!(
            args.windows(2)
                .any(|w| w == ["-qmp", "unix:/tmp/qmp.sock,server=on,wait=off"])
        );
        assert!(!args.iter().any(|a| a.contains("qemu-xhci")));
    }

    #[test]
    fn build_args_usb_matches_kernel_open_section_3() {
        let args = build_qemu_args(&sample_config(true));
        assert!(
            args.windows(2)
                .any(|w| { w == ["-device", "qemu-xhci,msi=off,msix=off,id=xhci,bus=pcie.1",] })
        );
        assert!(
            args.windows(2)
                .any(|w| w == ["-device", "usb-kbd,bus=xhci.0"])
        );
        assert!(
            args.windows(2)
                .any(|w| w == ["-device", "usb-tablet,bus=xhci.0"])
        );
        assert!(args.windows(2).any(|w| {
            w == [
                "-drive",
                "if=none,id=stick,format=raw,file=/target/ferrite.img",
            ]
        }));
        assert!(
            args.windows(2)
                .any(|w| w == ["-device", "usb-storage,drive=stick,bus=xhci.0"])
        );
        assert!(!args.iter().any(|a| a.contains("if=sd")));
    }

    #[test]
    fn build_args_without_disk_or_ssh_forward() {
        let mut cfg = sample_config(false);
        cfg.disk_image = None;
        cfg.ssh_port = 0;
        cfg.headless = false;
        cfg.qmp_socket = None;
        let args = build_qemu_args(&cfg);
        assert!(args.windows(2).any(|w| w == ["-nic", "user"]));
        assert!(!args.iter().any(|a| a == "-drive"));
        assert!(!args.iter().any(|a| a == "-display"));
        assert!(!args.iter().any(|a| a == "-qmp"));
    }

    #[test]
    fn key_spec_parser_handles_chords_named_keys_and_text() {
        let strokes = parse_key_spec("ctrl+alt+del ret Hi!").expect("valid key spec");
        assert_eq!(strokes.len(), 5);
        assert_eq!(strokes[0].qcodes, vec!["ctrl", "alt", "delete"]);
        assert_eq!(strokes[1].qcodes, vec!["ret"]);
        assert_eq!(strokes[2].qcodes, vec!["shift", "h"]);
        assert_eq!(strokes[3].qcodes, vec!["i"]);
        assert_eq!(strokes[4].qcodes, vec!["shift", "1"]);

        assert!(parse_key_spec("").is_err());
        assert!(parse_key_spec("ctrl+unknownkey").is_err());
    }

    #[test]
    fn click_scaling_maps_screen_bounds_to_tablet_range() {
        assert_eq!(
            scale_click_to_abs(ClickPoint { x: 0, y: 0 }, 1280, 720).unwrap(),
            (0, 0)
        );
        assert_eq!(
            scale_click_to_abs(ClickPoint { x: 1279, y: 719 }, 1280, 720).unwrap(),
            (32_767, 32_767)
        );
        let (mid_x, mid_y) = scale_click_to_abs(ClickPoint { x: 640, y: 360 }, 1280, 720).unwrap();
        assert!((16_300..=16_500).contains(&mid_x));
        assert!((16_300..=16_500).contains(&mid_y));
        assert!(scale_click_to_abs(ClickPoint { x: 1, y: 1 }, 0, 720).is_err());
    }

    #[test]
    fn ppm_to_png_produces_valid_png() {
        let mut ppm = b"P6\n# test comment\n2 2\n255\n".to_vec();
        ppm.extend_from_slice(&[255, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 255]);
        let png = ppm_to_png(&ppm).expect("convert ppm to png");
        let (w, h) = validate_screenshot_bytes(&png).expect("validate png");
        assert_eq!((w, h), (2, 2));
        assert!(validate_screenshot_bytes(&ppm).is_ok());
        assert!(ppm_to_png(b"P5\n2 2\n255\n0000").is_err());
        assert!(ppm_to_png(b"P6\n2 2\n255\n123").is_err());
    }
}
