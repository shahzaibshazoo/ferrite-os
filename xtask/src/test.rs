//! `cargo xtask test`: headless end-to-end QEMU test runner.
//!
//! Owned by Track 16 after `iface-xtask`.

use std::env;
use std::ffi::OsString;
use std::fmt::Write as _;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command as ProcessCommand, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use fe_fat::{Fat, Kind, MountOptions, read_table};
use fe_hal::fs::{FileSystem, NewNode};
use fe_hal::mock::TestLock;
use fe_hal::{BlockDevice, BlockError};
use fe_util::args::Command;

use crate::config::{SetupConf, XtaskError, valid_username};
use crate::paths::{
    MBR_TYPE_FAT32_LBA, SECTOR_SIZE, SETUP_CONF_DONE_NAME, SETUP_CONF_NAME, WorkspacePaths,
};
use crate::run::{
    QemuLaunchConfig, QemuSession, allocate_loopback_port, resolve_qemu_binary,
    unique_qmp_socket_path, validate_screenshot_bytes,
};

/// Default per-test timeout in seconds.
pub const DEFAULT_TEST_TIMEOUT_SECS: u64 = 60;

/// Environment variable selecting the test user name for serial and SSH tests.
pub const ENV_TEST_USER: &str = "FERRITE_TEST_USER";

/// Environment variable supplying the test password for serial login tests.
pub const ENV_TEST_PASSWORD: &str = "FERRITE_TEST_PASSWORD";

/// Environment variable pointing to a pre-provisioned SSH private key for `ssh`.
pub const ENV_TEST_SSH_KEY: &str = "FERRITE_TEST_SSH_KEY";

/// Default username created when provisioning an ephemeral SSH key on a test disk copy.
const DEFAULT_EPHEMERAL_TEST_USER: &str = "ferritetest";

/// Monotonic counter for unique test run workspace directories.
static TEST_RUN_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Metadata for one named end-to-end test in `cargo xtask test`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TestSpec {
    /// CLI test name passed to `cargo xtask test <NAME>`.
    pub name: &'static str,
    /// Short plain-English description shown by `--list`.
    pub summary: &'static str,
}

/// Canonical table of named end-to-end tests supported by `cargo xtask test`.
pub const TEST_SPECS: &[TestSpec] = &[
    TestSpec {
        name: "boot",
        summary: "Boot headless in QEMU and verify kernel, init and login prompt markers",
    },
    TestSpec {
        name: "login",
        summary: "Log in over serial console and run basic shell commands",
    },
    TestSpec {
        name: "persist",
        summary: "Write a file under /home, restart QEMU and verify it survives reboot",
    },
    TestSpec {
        name: "ssh",
        summary: "Connect over SSH on 127.0.0.1 with a test key, run commands and verify scp checksums",
    },
    TestSpec {
        name: "screenshot",
        summary: "Capture a QMP framebuffer screenshot and verify valid non-empty image output",
    },
];

/// Outcome status of a single test case.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TestStatus {
    /// The test completed all assertions within its timeout.
    Pass,
    /// The test failed an assertion, timed out or hit a missing runtime dependency.
    Fail,
    /// The test was skipped because optional credentials were not configured.
    Skip,
}

impl TestStatus {
    /// Short uppercase label used in terminal output and summary tables.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Pass => "PASS",
            Self::Fail => "FAIL",
            Self::Skip => "SKIP",
        }
    }
}

/// Recorded result for one executed test case.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TestOutcome {
    /// Name of the test from [`TEST_SPECS`].
    pub name: String,
    /// Pass, fail or skip outcome.
    pub status: TestStatus,
    /// Wall-clock duration of the test.
    pub duration: Duration,
    /// Short plain-English detail or failure reason.
    pub detail: String,
}

/// Aggregated results across a `cargo xtask test` run.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TestSummary {
    /// Outcomes in execution order.
    pub outcomes: Vec<TestOutcome>,
}

impl TestSummary {
    /// Number of passed tests.
    pub fn passed(&self) -> usize {
        self.outcomes
            .iter()
            .filter(|o| o.status == TestStatus::Pass)
            .count()
    }

    /// Number of failed tests.
    pub fn failed(&self) -> usize {
        self.outcomes
            .iter()
            .filter(|o| o.status == TestStatus::Fail)
            .count()
    }

    /// Number of skipped tests.
    pub fn skipped(&self) -> usize {
        self.outcomes
            .iter()
            .filter(|o| o.status == TestStatus::Skip)
            .count()
    }

    /// Formats a plain-text pass/fail/skip summary table.
    pub fn format_table(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(out, "Test summary:");
        let _ = writeln!(
            out,
            "  {:<12} {:<6} {:>7}  Detail",
            "Test", "Result", "Time"
        );
        let _ = writeln!(
            out,
            "  {:<12} {:<6} {:>7}  ------",
            "----", "------", "----"
        );
        for item in &self.outcomes {
            let secs = format!("{:.2}s", item.duration.as_secs_f64());
            let _ = writeln!(
                out,
                "  {:<12} {:<6} {:>7}  {}",
                item.name,
                item.status.label(),
                secs,
                item.detail
            );
        }
        let _ = writeln!(
            out,
            "Total: {} passed, {} failed, {} skipped ({} run)",
            self.passed(),
            self.failed(),
            self.skipped(),
            self.outcomes.len()
        );
        out
    }
}

/// Credentials supplied for serial console login and persistence tests.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SerialCredentials {
    /// Username configured on the target disk image.
    pub user: String,
    /// Password configured on the target disk image.
    pub password: String,
}

/// Validates a test username against `fe-users` and `/boot/setup.conf` rules.
pub fn validate_test_username(user: &str) -> Result<(), XtaskError> {
    if !valid_username(user) {
        return Err(XtaskError::config(
            ENV_TEST_USER,
            format!(
                "invalid username '{user}': expected [a-z][a-z0-9_-]{{0,31}} and not a reserved account"
            ),
        ));
    }
    Ok(())
}

/// Checks whether a persistence marker token uses only safe ASCII characters
/// (`A-Z`, `a-z`, `0-9`, `-`, `_`, `.`) and is non-empty.
pub fn valid_marker_token(token: &str) -> bool {
    !token.is_empty()
        && token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

fn resolve_ssh_test_user(env_user: Option<&str>) -> Result<String, XtaskError> {
    match env_user.filter(|v| !v.is_empty()) {
        Some(user) => {
            validate_test_username(user)?;
            Ok(user.to_string())
        }
        None => Ok(DEFAULT_EPHEMERAL_TEST_USER.to_string()),
    }
}

impl SerialCredentials {
    /// Parses and validates serial test credentials from optional user and password values.
    pub fn from_values(
        user: Option<&str>,
        password: Option<&str>,
    ) -> Result<Option<Self>, XtaskError> {
        let Some(user) = user.filter(|v| !v.is_empty()) else {
            return Ok(None);
        };
        validate_test_username(user)?;
        let Some(password) = password.filter(|v| !v.is_empty()) else {
            return Ok(None);
        };
        Ok(Some(Self {
            user: user.to_string(),
            password: password.to_string(),
        }))
    }

    /// Loads and validates serial test credentials from `FERRITE_TEST_USER` and `FERRITE_TEST_PASSWORD`.
    pub fn from_env() -> Result<Option<Self>, XtaskError> {
        let user = env::var(ENV_TEST_USER).ok();
        let password = env::var(ENV_TEST_PASSWORD).ok();
        Self::from_values(user.as_deref(), password.as_deref())
    }
}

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

/// Resolves requested test names against [`TEST_SPECS`].
pub fn resolve_selected_tests(requested: &[String]) -> Result<Vec<&'static TestSpec>, XtaskError> {
    if requested.is_empty() {
        return Ok(TEST_SPECS.iter().collect());
    }
    let mut selected = Vec::with_capacity(requested.len());
    for name in requested {
        let Some(spec) = TEST_SPECS.iter().find(|s| s.name == name) else {
            let valid: Vec<&str> = TEST_SPECS.iter().map(|s| s.name).collect();
            return Err(XtaskError::Usage(format!(
                "xtask test: unknown test '{name}'. Available tests: {}",
                valid.join(", ")
            )));
        };
        selected.push(spec);
    }
    Ok(selected)
}

/// Formats the `--list` output table of all named end-to-end tests.
pub fn format_test_list() -> String {
    let mut out = String::from("Available end to end tests:\n");
    for spec in TEST_SPECS {
        let _ = writeln!(out, "  {:<12} {}", spec.name, spec.summary);
    }
    out
}

/// Watches a serial session for kernel startup, init handoff and login prompt markers.
pub fn run_boot_check(session: &mut QemuSession, timeout: Duration) -> Result<String, XtaskError> {
    let deadline = Instant::now() + timeout;

    let rem = remaining_budget(deadline, "boot")?;
    let (idx, _) = session.wait_for_any(&["Ferrite ", "kernel panic"], rem)?;
    if idx == 1 {
        return Err(XtaskError::Process {
            program: "boot".to_string(),
            reason: "kernel panic detected during early startup".to_string(),
        });
    }

    let rem = remaining_budget(deadline, "boot")?;
    let (idx, _) = session.wait_for_any(&["login:", "kernel panic"], rem)?;
    if idx == 1 {
        return Err(XtaskError::Process {
            program: "boot".to_string(),
            reason: "kernel panic detected before login prompt".to_string(),
        });
    }

    let full_log = session.serial_log();
    let saw_init = full_log.contains("starting /bin/init") || full_log.contains("init:");
    if saw_init {
        Ok("saw Ferrite kernel banner, init startup and login prompt".to_string())
    } else {
        Ok("saw Ferrite kernel banner and login prompt".to_string())
    }
}

/// Authenticates over the serial console and verifies basic shell command execution.
pub fn run_login_sequence(
    session: &mut QemuSession,
    creds: &SerialCredentials,
    timeout: Duration,
) -> Result<String, XtaskError> {
    validate_test_username(&creds.user)?;
    let deadline = Instant::now() + timeout;
    authenticate_serial(session, creds, deadline)?;

    // Split the marker with empty single quotes so echoed input does not match stdout.
    session.send_line("echo FERRITE''_LOGIN_OK")?;
    let rem = remaining_budget(deadline, "login")?;
    let (idx, _) = session.wait_for_any(
        &["FERRITE_LOGIN_OK", "Login incorrect", "kernel panic"],
        rem,
    )?;
    if idx == 1 {
        return Err(XtaskError::Process {
            program: "login".to_string(),
            reason: "serial credentials rejected (Login incorrect)".to_string(),
        });
    }
    if idx == 2 {
        return Err(XtaskError::Process {
            program: "login".to_string(),
            reason: "kernel panic detected after login".to_string(),
        });
    }

    let rem = remaining_budget(deadline, "login")?;
    let _ = session.wait_for_any(&["$ ", "# "], rem.min(Duration::from_secs(5)));
    session.send_line("pwd && echo FERRITE''_PWD_OK")?;
    let rem = remaining_budget(deadline, "login")?;
    let (idx, captured) = session.wait_for_any(&["FERRITE_PWD_OK", "kernel panic"], rem)?;
    if idx == 1 {
        return Err(XtaskError::Process {
            program: "login".to_string(),
            reason: "kernel panic detected while running pwd".to_string(),
        });
    }
    let saw_abs_path = captured.lines().any(|line| {
        let cleaned = strip_ansi_escapes(line);
        let trimmed = cleaned.trim();
        trimmed.starts_with('/') && !trimmed.contains("pwd") && !trimmed.contains("$ ")
    });
    if !saw_abs_path {
        return Err(XtaskError::Process {
            program: "login".to_string(),
            reason: format!(
                "pwd did not print an absolute directory path: {}",
                captured.trim()
            ),
        });
    }

    let rem = remaining_budget(deadline, "login")?;
    let _ = session.wait_for_any(&["$ ", "# "], rem.min(Duration::from_secs(5)));
    session.send_line("id")?;
    let rem = remaining_budget(deadline, "login")?;
    let (idx, _) = session.wait_for_any(&["uid=", "kernel panic"], rem)?;
    if idx == 1 {
        return Err(XtaskError::Process {
            program: "login".to_string(),
            reason: "kernel panic detected while running id".to_string(),
        });
    }

    Ok(format!(
        "logged in as '{}' and verified echo, pwd and id",
        creds.user
    ))
}

fn authenticate_serial(
    session: &mut QemuSession,
    creds: &SerialCredentials,
    deadline: Instant,
) -> Result<(), XtaskError> {
    session.send_line(&creds.user)?;
    let rem = remaining_budget(deadline, "login")?;
    let (idx, _) = session.wait_for_any(&["Password:", "kernel panic"], rem)?;
    if idx == 1 {
        return Err(XtaskError::Process {
            program: "login".to_string(),
            reason: "kernel panic detected at username prompt".to_string(),
        });
    }

    session.send_line(&creds.password)?;
    // Wait for a shell prompt or explicit authentication failure so slow Argon2id
    // verification under TCG emulation never races command input.
    let rem = remaining_budget(deadline, "login")?;
    let (idx, _) = session.wait_for_any(&["$ ", "# ", "Login incorrect", "kernel panic"], rem)?;
    if idx == 2 {
        return Err(XtaskError::Process {
            program: "login".to_string(),
            reason: "serial credentials rejected (Login incorrect)".to_string(),
        });
    }
    if idx == 3 {
        return Err(XtaskError::Process {
            program: "login".to_string(),
            reason: "kernel panic detected during serial authentication".to_string(),
        });
    }
    Ok(())
}

/// Runs the two-boot persistence verification sequence against a session factory.
///
/// `spawn_session` receives `1` for the first boot and `2` for the post-reboot boot.
pub fn run_persist_sequence<F>(
    mut spawn_session: F,
    creds: &SerialCredentials,
    marker_token: &str,
    timeout: Duration,
) -> Result<String, XtaskError>
where
    F: FnMut(u32) -> Result<QemuSession, XtaskError>,
{
    validate_test_username(&creds.user)?;
    if !valid_marker_token(marker_token) {
        return Err(XtaskError::config(
            "marker_token",
            "marker token must be non-empty and contain only ASCII alphanumeric, '-', '_' or '.' characters",
        ));
    }
    let deadline = Instant::now() + timeout;
    let persist_path = format!("/home/{}/ferrite-persist-test.txt", creds.user);

    // Boot 1: write and sync the marker file, then power off cleanly.
    {
        let mut session = spawn_session(1)?;
        let rem = remaining_budget(deadline, "persist")?;
        run_boot_check(&mut session, rem)?;
        authenticate_serial(&mut session, creds, deadline)?;

        session.send_line(&format!(
            "echo '{marker_token}' > {persist_path} && sync && echo FERRITE''_PERSIST_WRITTEN"
        ))?;

        let rem = remaining_budget(deadline, "persist")?;
        let (idx, _) = session.wait_for_any(
            &["FERRITE_PERSIST_WRITTEN", "Login incorrect", "kernel panic"],
            rem,
        )?;
        if idx == 1 {
            return Err(XtaskError::Process {
                program: "persist".to_string(),
                reason: "serial credentials rejected during first boot".to_string(),
            });
        }
        if idx == 2 {
            return Err(XtaskError::Process {
                program: "persist".to_string(),
                reason: "kernel panic detected while writing persistent file".to_string(),
            });
        }

        if let Ok(rem) = remaining_budget(deadline, "persist") {
            let _ = session.wait_for_any(&["$ ", "# "], rem.min(Duration::from_secs(5)));
        }
        let _ = session.send_line("poweroff");
        let shutdown_budget = remaining_budget(deadline, "persist")?.min(Duration::from_secs(10));
        if session.wait_exit(shutdown_budget).is_err() {
            let _ = session.shutdown_or_kill(Duration::from_secs(2));
        }
    }

    // Boot 2: verify the exact marker token survived reboot on persistent storage.
    {
        let mut session = spawn_session(2)?;
        let rem = remaining_budget(deadline, "persist")?;
        run_boot_check(&mut session, rem)?;
        authenticate_serial(&mut session, creds, deadline)?;

        session.send_line(&format!("cat {persist_path}"))?;
        let rem = remaining_budget(deadline, "persist")?;
        let (idx, _) =
            session.wait_for_any(&[marker_token, "Login incorrect", "kernel panic"], rem)?;
        if idx == 1 {
            return Err(XtaskError::Process {
                program: "persist".to_string(),
                reason: "serial credentials rejected after reboot".to_string(),
            });
        }
        if idx == 2 {
            return Err(XtaskError::Process {
                program: "persist".to_string(),
                reason: "kernel panic detected after reboot".to_string(),
            });
        }

        let _ = session.shutdown_or_kill(Duration::from_secs(2));
    }

    Ok(format!("verified {persist_path} survived clean restart"))
}

/// Waits for early kernel output, checks for panics during settle, captures a QMP screenshot and validates it.
pub fn run_screenshot_sequence(
    session: &mut QemuSession,
    shot_path: &Path,
    settle_delay: Duration,
    timeout: Duration,
) -> Result<(u32, u32, usize), XtaskError> {
    let deadline = Instant::now() + timeout;

    let rem = remaining_budget(deadline, "screenshot")?;
    let (idx, _) = session.wait_for_any(&["Ferrite ", "kernel panic"], rem)?;
    if idx == 1 {
        return Err(XtaskError::Process {
            program: "screenshot".to_string(),
            reason: "kernel panic detected before screenshot capture".to_string(),
        });
    }

    let settle = remaining_budget(deadline, "screenshot")?.min(settle_delay);
    let settle_until = Instant::now() + settle;
    while Instant::now() < settle_until {
        if session.serial_log().contains("kernel panic") {
            return Err(XtaskError::Process {
                program: "screenshot".to_string(),
                reason: "kernel panic detected during screenshot settle wait".to_string(),
            });
        }
        if let Some(status) = session.try_wait()? {
            if session.serial_log().contains("kernel panic") {
                return Err(XtaskError::Process {
                    program: "screenshot".to_string(),
                    reason: "kernel panic detected during screenshot settle wait".to_string(),
                });
            }
            return Err(XtaskError::Process {
                program: "screenshot".to_string(),
                reason: format!(
                    "emulator exited with {status} before screenshot capture (stderr: {})",
                    session.stderr_log().trim()
                ),
            });
        }
        let step = settle_until
            .saturating_duration_since(Instant::now())
            .min(Duration::from_millis(25));
        if !step.is_zero() {
            thread::sleep(step);
        }
    }

    if session.serial_log().contains("kernel panic") {
        return Err(XtaskError::Process {
            program: "screenshot".to_string(),
            reason: "kernel panic detected before QMP screenshot capture".to_string(),
        });
    }

    let rem = remaining_budget(deadline, "screenshot")?;
    let mut qmp = session.connect_qmp(rem)?;
    let rem = remaining_budget(deadline, "screenshot")?;
    qmp.screendump(shot_path, rem)?;
    let bytes =
        fs::read(shot_path).map_err(|e| XtaskError::io(shot_path.display().to_string(), e))?;
    let (width, height) = validate_screenshot_bytes(&bytes)?;
    Ok((width, height, bytes.len()))
}

/// Polls `127.0.0.1:<port>` until an SSH server sends its `SSH-2.0-` banner.
pub fn wait_for_ssh_banner(port: u16, timeout: Duration) -> Result<String, XtaskError> {
    let deadline = Instant::now() + timeout;
    let addr: SocketAddr = ([127, 0, 0, 1], port).into();
    let mut last_err = String::from("no SSH response yet");

    while Instant::now() < deadline {
        let step_timeout = deadline
            .saturating_duration_since(Instant::now())
            .min(Duration::from_secs(2));
        match TcpStream::connect_timeout(&addr, step_timeout) {
            Ok(mut stream) => {
                let _ = stream.set_read_timeout(Some(step_timeout));
                let mut buf = [0u8; 256];
                match stream.read(&mut buf) {
                    Ok(n) if n > 0 => {
                        let line_bytes = buf[..n]
                            .split(|&b| b == b'\r' || b == b'\n')
                            .next()
                            .unwrap_or(&buf[..n]);
                        let banner = String::from_utf8_lossy(line_bytes).trim().to_string();
                        if banner.starts_with("SSH-") {
                            return Ok(banner);
                        }
                        last_err = format!("unexpected banner '{banner}'");
                    }
                    Ok(_) => {
                        last_err = "connection closed before SSH banner (sshd may not be running)"
                            .to_string();
                    }
                    Err(e) => {
                        last_err = format!("read banner failed: {e}");
                    }
                }
            }
            Err(e) => {
                last_err = format!("connect failed: {e}");
            }
        }
        thread::sleep(Duration::from_millis(250));
    }

    Err(XtaskError::Process {
        program: "ssh".to_string(),
        reason: format!(
            "sshd did not accept SSH on 127.0.0.1:{port} within {:.1}s ({last_err})",
            timeout.as_secs_f64()
        ),
    })
}

/// Generates a temporary passphrase-free Ed25519 key pair in `dir` via `ssh-keygen`.
pub fn generate_ephemeral_ed25519_key(
    dir: &Path,
    name: &str,
) -> Result<(PathBuf, PathBuf), XtaskError> {
    fs::create_dir_all(dir).map_err(|e| XtaskError::io(dir.display().to_string(), e))?;
    let priv_path = dir.join(name);
    let pub_path = dir.join(format!("{name}.pub"));
    let _ = fs::remove_file(&priv_path);
    let _ = fs::remove_file(&pub_path);

    let output = ProcessCommand::new("ssh-keygen")
        .args([
            "-q",
            "-t",
            "ed25519",
            "-N",
            "",
            "-C",
            "ferrite-xtask-test",
            "-f",
        ])
        .arg(&priv_path)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| XtaskError::Process {
            program: "ssh-keygen".to_string(),
            reason: format!("failed to run ssh-keygen: {e}"),
        })?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(XtaskError::Process {
            program: "ssh-keygen".to_string(),
            reason: format!("key generation failed ({}): {stderr}", output.status),
        });
    }

    Ok((priv_path, pub_path))
}

fn build_ssh_command_args(
    port: u16,
    user: &str,
    key_path: &Path,
    remote_cmd: &str,
    timeout: Duration,
) -> Result<Vec<OsString>, XtaskError> {
    validate_test_username(user)?;
    let connect_secs = timeout.as_secs().clamp(1, 15).to_string();
    let port_str = port.to_string();
    let target = format!("{user}@127.0.0.1");
    let mut args: Vec<OsString> = [
        "-F",
        "/dev/null",
        "-o",
        "StrictHostKeyChecking=no",
        "-o",
        "UserKnownHostsFile=/dev/null",
        "-o",
        "IdentitiesOnly=yes",
        "-o",
        "BatchMode=yes",
        "-o",
        "LogLevel=ERROR",
        "-o",
        &format!("ConnectTimeout={connect_secs}"),
        "-i",
    ]
    .into_iter()
    .map(OsString::from)
    .collect();
    args.push(key_path.as_os_str().to_os_string());
    args.extend(["-p", &port_str, "--", &target, remote_cmd].map(OsString::from));
    Ok(args)
}

fn build_scp_args(
    port: u16,
    key_path: &Path,
    src: &std::ffi::OsStr,
    dst: &std::ffi::OsStr,
) -> Vec<OsString> {
    let port_str = port.to_string();
    let mut args: Vec<OsString> = [
        "-F",
        "/dev/null",
        "-o",
        "StrictHostKeyChecking=no",
        "-o",
        "UserKnownHostsFile=/dev/null",
        "-o",
        "IdentitiesOnly=yes",
        "-o",
        "BatchMode=yes",
        "-o",
        "LogLevel=ERROR",
        "-i",
    ]
    .into_iter()
    .map(OsString::from)
    .collect();
    args.push(key_path.as_os_str().to_os_string());
    args.extend(["-P", &port_str, "--"].map(OsString::from));
    args.push(src.to_os_string());
    args.push(dst.to_os_string());
    args
}

/// Runs a single command over SSH against `127.0.0.1:<port>` with strict test isolation.
pub fn run_ssh_command(
    port: u16,
    user: &str,
    key_path: &Path,
    remote_cmd: &str,
    timeout: Duration,
) -> Result<String, XtaskError> {
    let args = build_ssh_command_args(port, user, key_path, remote_cmd, timeout)?;
    let mut cmd = ProcessCommand::new("ssh");
    cmd.args(&args);

    run_command_with_timeout(cmd, "ssh", timeout)
}

/// Copies a test payload to the guest and back with `scp` and verifies exact SHA-256 equality.
pub fn run_scp_roundtrip(
    port: u16,
    user: &str,
    key_path: &Path,
    tmp_dir: &Path,
    timeout: Duration,
) -> Result<String, XtaskError> {
    validate_test_username(user)?;
    let deadline = Instant::now() + timeout;
    let payload: Vec<u8> = (0..16_384u32)
        .map(|i| ((i.wrapping_mul(31).wrapping_add(17)) & 0xFF) as u8)
        .collect();
    let expected_hash = sha256_hex(&payload);

    let src_path = tmp_dir.join("scp-upload.bin");
    let dst_path = tmp_dir.join("scp-download.bin");
    fs::write(&src_path, &payload)
        .map_err(|e| XtaskError::io(src_path.display().to_string(), e))?;
    let _ = fs::remove_file(&dst_path);

    let remote_spec = OsString::from(format!("{user}@127.0.0.1:/tmp/ferrite-xtask-scp.bin"));

    let rem = remaining_budget(deadline, "scp")?;
    let mut up = ProcessCommand::new("scp");
    up.args(build_scp_args(
        port,
        key_path,
        src_path.as_os_str(),
        remote_spec.as_os_str(),
    ));
    run_command_with_timeout(up, "scp", rem)?;

    let rem = remaining_budget(deadline, "scp")?;
    let mut down = ProcessCommand::new("scp");
    down.args(build_scp_args(
        port,
        key_path,
        remote_spec.as_os_str(),
        dst_path.as_os_str(),
    ));
    run_command_with_timeout(down, "scp", rem)?;

    let downloaded =
        fs::read(&dst_path).map_err(|e| XtaskError::io(dst_path.display().to_string(), e))?;
    let actual_hash = sha256_hex(&downloaded);
    if downloaded != payload || actual_hash != expected_hash {
        return Err(XtaskError::Process {
            program: "scp".to_string(),
            reason: format!(
                "checksum mismatch after scp roundtrip: expected {expected_hash}, got {actual_hash}"
            ),
        });
    }
    Ok(actual_hash)
}

/// Maximum captured bytes per child stream in [`run_command_with_timeout`].
const MAX_COMMAND_OUTPUT_BYTES: usize = 4 * 1024 * 1024;

fn spawn_bounded_reader<R: Read + Send + 'static>(
    mut reader: R,
    limit: usize,
) -> thread::JoinHandle<Vec<u8>> {
    thread::spawn(move || {
        let mut out = Vec::new();
        let mut chunk = [0u8; 8192];
        loop {
            match reader.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    let avail = limit.saturating_sub(out.len());
                    if avail > 0 {
                        out.extend_from_slice(&chunk[..n.min(avail)]);
                    }
                }
            }
        }
        out
    })
}

/// Runs a host child command with a hard timeout while draining stdout and stderr concurrently.
pub fn run_command_with_timeout(
    mut cmd: ProcessCommand,
    label: &str,
    timeout: Duration,
) -> Result<String, XtaskError> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| XtaskError::Process {
        program: label.to_string(),
        reason: format!("failed to spawn {label}: {e}"),
    })?;

    let stdout_handle = child
        .stdout
        .take()
        .map(|r| spawn_bounded_reader(r, MAX_COMMAND_OUTPUT_BYTES));
    let stderr_handle = child
        .stderr
        .take()
        .map(|r| spawn_bounded_reader(r, MAX_COMMAND_OUTPUT_BYTES));

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    break Err(XtaskError::Process {
                        program: label.to_string(),
                        reason: format!("timed out after {:.1}s", timeout.as_secs_f64()),
                    });
                }
                thread::sleep(Duration::from_millis(25));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                break Err(XtaskError::io(label, e));
            }
        }
    };

    let stdout_bytes = stdout_handle
        .and_then(|h| h.join().ok())
        .unwrap_or_default();
    let stderr_bytes = stderr_handle
        .and_then(|h| h.join().ok())
        .unwrap_or_default();

    let status = status?;
    if !status.success() {
        let stderr = String::from_utf8_lossy(&stderr_bytes).trim().to_string();
        return Err(XtaskError::Process {
            program: label.to_string(),
            reason: format!("exited with {status}: {stderr}"),
        });
    }
    Ok(String::from_utf8_lossy(&stdout_bytes).into_owned())
}

/// Computes the lowercase hex SHA-256 digest of `data` (FIPS 180-4, pure Rust).
pub fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a_2f98,
        0x7137_4491,
        0xb5c0_fbcf,
        0xe9b5_dba5,
        0x3956_c25b,
        0x59f1_11f1,
        0x923f_82a4,
        0xab1c_5ed5,
        0xd807_aa98,
        0x1283_5b01,
        0x2431_85be,
        0x550c_7dc3,
        0x72be_5d74,
        0x80de_b1fe,
        0x9bdc_06a7,
        0xc19b_f174,
        0xe49b_69c1,
        0xefbe_4786,
        0x0fc1_9dc6,
        0x240c_a1cc,
        0x2de9_2c6f,
        0x4a74_84aa,
        0x5cb0_a9dc,
        0x76f9_88da,
        0x983e_5152,
        0xa831_c66d,
        0xb003_27c8,
        0xbf59_7fc7,
        0xc6e0_0bf3,
        0xd5a7_9147,
        0x06ca_6351,
        0x1429_2967,
        0x27b7_0a85,
        0x2e1b_2138,
        0x4d2c_6dfc,
        0x5338_0d13,
        0x650a_7354,
        0x766a_0abb,
        0x81c2_c92e,
        0x9272_2c85,
        0xa2bf_e8a1,
        0xa81a_664b,
        0xc24b_8b70,
        0xc76c_51a3,
        0xd192_e819,
        0xd699_0624,
        0xf40e_3585,
        0x106a_a070,
        0x19a4_c116,
        0x1e37_6c08,
        0x2748_774c,
        0x34b0_bcb5,
        0x391c_0cb3,
        0x4ed8_aa4a,
        0x5b9c_ca4f,
        0x682e_6ff3,
        0x748f_82ee,
        0x78a5_636f,
        0x84c8_7814,
        0x8cc7_0208,
        0x90be_fffa,
        0xa450_6ceb,
        0xbef9_a3f7,
        0xc671_78f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09_e667,
        0xbb67_ae85,
        0x3c6e_f372,
        0xa54f_f53a,
        0x510e_527f,
        0x9b05_688c,
        0x1f83_d9ab,
        0x5be0_cd19,
    ];

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity(data.len() + 72);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for block in padded.as_chunks::<64>().0 {
        let mut w = [0u32; 64];
        for (i, word) in block.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes(*word);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut hex = String::with_capacity(64);
    for word in h {
        let _ = write!(hex, "{word:08x}");
    }
    hex
}

struct FileSliceBlockDevice {
    file: Mutex<File>,
    offset_bytes: u64,
    blocks: u64,
}

impl FileSliceBlockDevice {
    fn open_range(path: &Path, start_block: u64, blocks: u64) -> Result<Self, XtaskError> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
            .map_err(|e| XtaskError::io(path.display().to_string(), e))?;
        let offset_bytes = start_block
            .checked_mul(SECTOR_SIZE)
            .ok_or_else(|| XtaskError::config("image", "partition byte offset overflow"))?;
        Ok(Self {
            file: Mutex::new(file),
            offset_bytes,
            blocks,
        })
    }

    fn open_whole(path: &Path) -> Result<Self, XtaskError> {
        let meta = fs::metadata(path).map_err(|e| XtaskError::io(path.display().to_string(), e))?;
        let blocks = meta.len() / SECTOR_SIZE;
        Self::open_range(path, 0, blocks)
    }
}

impl BlockDevice for FileSliceBlockDevice {
    fn block_count(&self) -> u64 {
        self.blocks
    }

    fn read_blocks(&self, lba: u64, buf: &mut [u8]) -> Result<(), BlockError> {
        if !buf.len().is_multiple_of(SECTOR_SIZE as usize) {
            return Err(BlockError::OutOfRange);
        }
        let count = (buf.len() as u64) / SECTOR_SIZE;
        if lba.checked_add(count).is_none_or(|end| end > self.blocks) {
            return Err(BlockError::OutOfRange);
        }
        let pos = self
            .offset_bytes
            .checked_add(lba.checked_mul(SECTOR_SIZE).ok_or(BlockError::OutOfRange)?)
            .ok_or(BlockError::OutOfRange)?;
        let mut f = self.file.lock().map_err(|_| BlockError::Io)?;
        f.seek(SeekFrom::Start(pos)).map_err(|_| BlockError::Io)?;
        f.read_exact(buf).map_err(|_| BlockError::Io)
    }

    fn write_blocks(&self, lba: u64, buf: &[u8]) -> Result<(), BlockError> {
        if !buf.len().is_multiple_of(SECTOR_SIZE as usize) {
            return Err(BlockError::OutOfRange);
        }
        let count = (buf.len() as u64) / SECTOR_SIZE;
        if lba.checked_add(count).is_none_or(|end| end > self.blocks) {
            return Err(BlockError::OutOfRange);
        }
        let pos = self
            .offset_bytes
            .checked_add(lba.checked_mul(SECTOR_SIZE).ok_or(BlockError::OutOfRange)?)
            .ok_or(BlockError::OutOfRange)?;
        let mut f = self.file.lock().map_err(|_| BlockError::Io)?;
        f.seek(SeekFrom::Start(pos)).map_err(|_| BlockError::Io)?;
        f.write_all(buf).map_err(|_| BlockError::Io)
    }

    fn flush(&self) -> Result<(), BlockError> {
        let f = self.file.lock().map_err(|_| BlockError::Io)?;
        f.sync_data().map_err(|_| BlockError::Io)
    }
}

/// Writes a key-only `/boot/setup.conf` onto a temporary MBR+FAT32 disk copy if unconfigured.
///
/// Returns `Ok(true)` when a new `setup.conf` was written, or `Ok(false)` when
/// `setup.conf` or `setup.conf.done` was already present on the boot partition.
pub fn provision_ssh_key_if_unconfigured(
    disk_image: &Path,
    user: &str,
    ssh_pubkey: &str,
) -> Result<bool, XtaskError> {
    let whole = FileSliceBlockDevice::open_whole(disk_image)?;
    let table = read_table(&whole).map_err(|e| XtaskError::Message {
        subject: disk_image.display().to_string(),
        reason: format!("cannot read partition table: {e:?}"),
    })?;
    let Some(boot_part) = table
        .entries
        .iter()
        .find(|e| matches!(e.kind, Kind::Mbr(MBR_TYPE_FAT32_LBA)))
    else {
        return Err(XtaskError::Message {
            subject: disk_image.display().to_string(),
            reason: "FAT32 boot partition not found in disk image".to_string(),
        });
    };

    let part_dev = FileSliceBlockDevice::open_range(disk_image, boot_part.start, boot_part.blocks)?;
    let fat = Fat::<TestLock>::mount(std::sync::Arc::new(part_dev), MountOptions::default())
        .map_err(|e| XtaskError::Message {
            subject: disk_image.display().to_string(),
            reason: format!("cannot mount FAT32 boot partition: {e:?}"),
        })?;
    let root = fat.root();
    if fat.lookup(root, SETUP_CONF_NAME).is_ok() || fat.lookup(root, SETUP_CONF_DONE_NAME).is_ok() {
        let _ = fat.unmount();
        return Ok(false);
    }

    let mut conf = SetupConf::new(user);
    conf.ssh_key = Some(ssh_pubkey.trim().to_string());
    let rendered = conf.to_config_string()?;

    let ino = fat
        .create(
            root,
            SETUP_CONF_NAME,
            NewNode {
                mode: 0o600,
                uid: 0,
                gid: 0,
                now: 0,
            },
        )
        .map_err(|e| XtaskError::Message {
            subject: SETUP_CONF_NAME.to_string(),
            reason: format!("cannot create /boot/{SETUP_CONF_NAME}: {e:?}"),
        })?;
    fat.write(ino, 0, rendered.as_bytes(), 0)
        .map_err(|e| XtaskError::Message {
            subject: SETUP_CONF_NAME.to_string(),
            reason: format!("cannot write /boot/{SETUP_CONF_NAME}: {e:?}"),
        })?;
    fat.sync().map_err(|e| XtaskError::Message {
        subject: SETUP_CONF_NAME.to_string(),
        reason: format!("cannot sync FAT32 boot partition: {e:?}"),
    })?;
    fat.unmount().map_err(|e| XtaskError::Message {
        subject: SETUP_CONF_NAME.to_string(),
        reason: format!("cannot unmount FAT32 boot partition: {e:?}"),
    })?;
    Ok(true)
}

fn resolve_or_provision_ssh_key(
    disk: &Path,
    user: &str,
    run_dir: &Path,
    key_env: Option<&Path>,
) -> Result<PathBuf, XtaskError> {
    if let Some(p) = key_env {
        if !p.is_file() {
            return Err(XtaskError::config(
                ENV_TEST_SSH_KEY,
                format!("key file not found at {}", p.display()),
            ));
        }
        return Ok(p.to_path_buf());
    }

    let (priv_path, pub_path) = generate_ephemeral_ed25519_key(run_dir, "test_ed25519")?;
    let pub_text = fs::read_to_string(&pub_path)
        .map_err(|e| XtaskError::io(pub_path.display().to_string(), e))?;
    if !provision_ssh_key_if_unconfigured(disk, user, &pub_text)? {
        return Err(XtaskError::config(
            ENV_TEST_SSH_KEY,
            format!(
                "disk image is already configured with /boot/{SETUP_CONF_NAME} or /boot/{SETUP_CONF_DONE_NAME}, set {ENV_TEST_SSH_KEY} to a matching private key"
            ),
        ));
    }
    Ok(priv_path)
}

struct LiveTestContext<'a> {
    paths: &'a WorkspacePaths,
    opts: &'a TestOptions,
    qemu_bin: PathBuf,
    run_dir: PathBuf,
    explicit_selection: bool,
}

impl<'a> LiveTestContext<'a> {
    fn base_launch_config(
        &self,
        disk_image: Option<PathBuf>,
        ssh_port: u16,
        qmp_socket: Option<PathBuf>,
    ) -> QemuLaunchConfig {
        QemuLaunchConfig {
            qemu_bin: self.qemu_bin.clone(),
            kernel: self.paths.kernel_image(),
            dtb: self.paths.dtb_file(),
            initrd: Some(self.paths.system_image()),
            disk_image,
            append: Some("panic=0".to_string()),
            ssh_port,
            usb: false,
            headless: true,
            no_reboot: true,
            qmp_socket,
            extra_args: Vec::new(),
        }
    }

    fn copy_disk_for_test(&self, test_name: &str) -> Result<PathBuf, XtaskError> {
        if !self.opts.image.is_file() {
            return Err(XtaskError::Message {
                subject: self.opts.image.display().to_string(),
                reason: "disk image not found, run 'cargo xtask image' first".to_string(),
            });
        }
        let dst = self.run_dir.join(format!("{test_name}-disk.img"));
        fs::copy(&self.opts.image, &dst)
            .map_err(|e| XtaskError::io(dst.display().to_string(), e))?;
        Ok(dst)
    }

    fn copy_optional_disk_for_test(&self, test_name: &str) -> Result<Option<PathBuf>, XtaskError> {
        if self.opts.image.is_file() {
            Ok(Some(self.copy_disk_for_test(test_name)?))
        } else if self.opts.image != self.paths.disk_image() {
            Err(XtaskError::Message {
                subject: self.opts.image.display().to_string(),
                reason: "disk image not found, run 'cargo xtask image' first".to_string(),
            })
        } else {
            Ok(None)
        }
    }

    fn run_one(&self, spec: &TestSpec) -> TestOutcome {
        let start = Instant::now();
        let timeout = Duration::from_secs(self.opts.timeout_secs);
        let result = match spec.name {
            "boot" => self.test_boot(timeout),
            "login" => self.test_login(timeout),
            "persist" => self.test_persist(timeout),
            "ssh" => self.test_ssh(timeout),
            "screenshot" => self.test_screenshot(timeout),
            other => Err(XtaskError::Usage(format!("unknown test '{other}'"))),
        };
        let duration = start.elapsed();
        match result {
            Ok((status, detail)) => TestOutcome {
                name: spec.name.to_string(),
                status,
                duration,
                detail,
            },
            Err(err) => TestOutcome {
                name: spec.name.to_string(),
                status: TestStatus::Fail,
                duration,
                detail: err.to_string(),
            },
        }
    }

    fn test_boot(&self, timeout: Duration) -> Result<(TestStatus, String), XtaskError> {
        let disk = self.copy_optional_disk_for_test("boot")?;
        let cfg = self.base_launch_config(disk, 0, None);
        let log_path = self.run_dir.join("boot-serial.log");
        let mut session = QemuSession::spawn_qemu(&cfg, Some(&log_path), false, false)?;
        let detail = run_boot_check(&mut session, timeout)?;
        let _ = session.shutdown_or_kill(Duration::from_secs(2));
        Ok((TestStatus::Pass, detail))
    }

    fn test_login(&self, timeout: Duration) -> Result<(TestStatus, String), XtaskError> {
        let Some(creds) = SerialCredentials::from_env()? else {
            let msg = format!(
                "set {ENV_TEST_USER} and {ENV_TEST_PASSWORD} matching the account in the disk image"
            );
            return if self.explicit_selection {
                Err(XtaskError::config("login", msg))
            } else {
                Ok((TestStatus::Skip, msg))
            };
        };

        let disk = self.copy_disk_for_test("login")?;
        let cfg = self.base_launch_config(Some(disk), 0, None);
        let log_path = self.run_dir.join("login-serial.log");
        let deadline = Instant::now() + timeout;
        let mut session = QemuSession::spawn_qemu(&cfg, Some(&log_path), false, false)?;
        let rem = remaining_budget(deadline, "login")?;
        run_boot_check(&mut session, rem)?;
        let rem = remaining_budget(deadline, "login")?;
        let detail = run_login_sequence(&mut session, &creds, rem)?;
        let _ = session.shutdown_or_kill(Duration::from_secs(2));
        Ok((TestStatus::Pass, detail))
    }

    fn test_persist(&self, timeout: Duration) -> Result<(TestStatus, String), XtaskError> {
        let Some(creds) = SerialCredentials::from_env()? else {
            let msg = format!(
                "set {ENV_TEST_USER} and {ENV_TEST_PASSWORD} matching the account in the disk image"
            );
            return if self.explicit_selection {
                Err(XtaskError::config("persist", msg))
            } else {
                Ok((TestStatus::Skip, msg))
            };
        };

        let disk = self.copy_disk_for_test("persist")?;
        let token = format!(
            "ferrite-persist-{}-{}",
            std::process::id(),
            TEST_RUN_COUNTER.fetch_add(1, Ordering::Relaxed)
        );
        let detail = run_persist_sequence(
            |boot_idx| {
                let cfg = self.base_launch_config(Some(disk.clone()), 0, None);
                let log_path = self.run_dir.join(format!("persist-boot{boot_idx}.log"));
                QemuSession::spawn_qemu(&cfg, Some(&log_path), false, false)
            },
            &creds,
            &token,
            timeout,
        )?;
        Ok((TestStatus::Pass, detail))
    }

    fn test_ssh(&self, timeout: Duration) -> Result<(TestStatus, String), XtaskError> {
        let deadline = Instant::now() + timeout;
        let disk = self.copy_disk_for_test("ssh")?;
        let port = allocate_loopback_port()?;

        let user = resolve_ssh_test_user(env::var(ENV_TEST_USER).ok().as_deref())?;

        let key_env = env::var_os(ENV_TEST_SSH_KEY)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from);
        let priv_key =
            resolve_or_provision_ssh_key(&disk, &user, &self.run_dir, key_env.as_deref())?;

        let cfg = self.base_launch_config(Some(disk), port, None);
        let log_path = self.run_dir.join("ssh-serial.log");
        let mut session = QemuSession::spawn_qemu(&cfg, Some(&log_path), false, false)?;

        let rem = remaining_budget(deadline, "ssh")?;
        run_boot_check(&mut session, rem)?;

        let rem = remaining_budget(deadline, "ssh")?;
        let banner = wait_for_ssh_banner(port, rem)?;

        let rem = remaining_budget(deadline, "ssh")?;
        let out = run_ssh_command(
            port,
            &user,
            &priv_key,
            "echo FERRITE_SSH_OK && pwd && id",
            rem,
        )?;
        if !out.contains("FERRITE_SSH_OK") {
            return Err(XtaskError::Process {
                program: "ssh".to_string(),
                reason: format!("remote command output missing marker: {}", out.trim()),
            });
        }

        let rem = remaining_budget(deadline, "ssh")?;
        let digest = run_scp_roundtrip(port, &user, &priv_key, &self.run_dir, rem)?;
        let _ = session.shutdown_or_kill(Duration::from_secs(2));

        Ok((
            TestStatus::Pass,
            format!("SSH banner '{banner}', exec ok, scp sha256 {digest}"),
        ))
    }

    fn test_screenshot(&self, timeout: Duration) -> Result<(TestStatus, String), XtaskError> {
        let qmp_sock = unique_qmp_socket_path(&self.run_dir, "shot")?;
        let disk = self.copy_optional_disk_for_test("screenshot")?;
        let cfg = self.base_launch_config(disk, 0, Some(qmp_sock));
        let log_path = self.run_dir.join("screenshot-serial.log");
        let mut session = QemuSession::spawn_qemu(&cfg, Some(&log_path), false, true)?;
        let shot_path = self.run_dir.join("screenshot.png");

        let (width, height, byte_len) = run_screenshot_sequence(
            &mut session,
            &shot_path,
            Duration::from_millis(500),
            timeout,
        )?;
        let _ = session.shutdown_or_kill(Duration::from_secs(2));

        Ok((
            TestStatus::Pass,
            format!("captured valid {width}x{height} PNG ({byte_len} bytes)"),
        ))
    }
}

fn remaining_budget(deadline: Instant, subject: &str) -> Result<Duration, XtaskError> {
    let rem = deadline.saturating_duration_since(Instant::now());
    if rem.is_zero() {
        Err(XtaskError::Process {
            program: subject.to_string(),
            reason: "test timeout exceeded".to_string(),
        })
    } else {
        Ok(rem)
    }
}

/// Executes `xtask test`.
pub fn execute(paths: &WorkspacePaths, opts: &TestOptions) -> Result<(), XtaskError> {
    if opts.list {
        print!("{}", format_test_list());
        return Ok(());
    }

    let selected = resolve_selected_tests(&opts.tests)?;
    let qemu_bin = resolve_qemu_binary()?;

    let kernel = paths.kernel_image();
    if !kernel.is_file() {
        return Err(XtaskError::Message {
            subject: kernel.display().to_string(),
            reason: "kernel image not found, run 'cargo xtask build' first".to_string(),
        });
    }
    let dtb = paths.dtb_file();
    if !dtb.is_file() {
        return Err(XtaskError::Message {
            subject: dtb.display().to_string(),
            reason: "device tree blob not found under third_party/firmware".to_string(),
        });
    }
    let initrd = paths.system_image();
    if !initrd.is_file() {
        return Err(XtaskError::Message {
            subject: initrd.display().to_string(),
            reason: "system ramdisk not found, run 'cargo xtask build' first".to_string(),
        });
    }
    if !opts.image.is_file() && opts.image != paths.disk_image() {
        return Err(XtaskError::Message {
            subject: opts.image.display().to_string(),
            reason: "disk image not found, run 'cargo xtask image' first".to_string(),
        });
    }

    let seq = TEST_RUN_COUNTER.fetch_add(1, Ordering::Relaxed);
    let run_dir = paths
        .tmp_dir()
        .join(format!("test-{}-{seq}", std::process::id()));
    fs::create_dir_all(&run_dir).map_err(|e| XtaskError::io(run_dir.display().to_string(), e))?;

    let ctx = LiveTestContext {
        paths,
        opts,
        qemu_bin,
        run_dir: run_dir.clone(),
        explicit_selection: !opts.tests.is_empty(),
    };

    let mut summary = TestSummary::default();
    for spec in selected {
        println!(
            "test: running {} (timeout {}s)",
            spec.name, opts.timeout_secs
        );
        let outcome = ctx.run_one(spec);
        println!(
            "test: [{}] {} ({:.2}s): {}",
            outcome.status.label(),
            outcome.name,
            outcome.duration.as_secs_f64(),
            outcome.detail
        );
        summary.outcomes.push(outcome);
    }

    print!("\n{}", summary.format_table());

    if opts.keep_artifacts {
        println!("test: kept artifacts in {}", run_dir.display());
    } else {
        let _ = fs::remove_dir_all(&run_dir);
    }

    if summary.failed() > 0 {
        return Err(XtaskError::Message {
            subject: "test".to_string(),
            reason: format!(
                "{} of {} tests failed",
                summary.failed(),
                summary.outcomes.len()
            ),
        });
    }
    Ok(())
}

/// Parses arguments and runs `xtask test`.
pub fn run(paths: &WorkspacePaths, args: &[String]) -> Result<(), XtaskError> {
    let opts = parse_args(paths, args)?;
    execute(paths, &opts)
}

/// Strips ANSI CSI, OSC, and simple 2-byte ESC sequences while preserving UTF-8 boundaries.
pub fn strip_ansi_escapes(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == 0x1b {
            if i + 1 >= bytes.len() {
                break;
            }
            match bytes[i + 1] {
                b'[' => {
                    let mut j = i + 2;
                    while j < bytes.len() && !(0x40..=0x7E).contains(&bytes[j]) {
                        j += 1;
                    }
                    i = if j < bytes.len() { j + 1 } else { bytes.len() };
                }
                b']' => {
                    let mut j = i + 2;
                    while j < bytes.len() {
                        if bytes[j] == 0x07 {
                            j += 1;
                            break;
                        }
                        if bytes[j] == 0x1b && j + 1 < bytes.len() && bytes[j + 1] == b'\\' {
                            j += 2;
                            break;
                        }
                        j += 1;
                    }
                    i = j;
                }
                b if b.is_ascii() => {
                    i += 2;
                }
                _ => {
                    i += 1;
                }
            }
            continue;
        }
        let ch = input[i..].chars().next().unwrap_or('\0');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::EXIT_USAGE;
    use fe_fat::{MbrPartition, MkfsOptions, mkfs, write_mbr};

    #[test]
    fn test_selection_and_unknown_name_validation() {
        let all = resolve_selected_tests(&[]).expect("all tests");
        assert_eq!(all.len(), TEST_SPECS.len());
        assert_eq!(all[0].name, "boot");

        let subset = resolve_selected_tests(&["boot".to_string(), "persist".to_string()])
            .expect("subset tests");
        assert_eq!(subset.len(), 2);
        assert_eq!(subset[1].name, "persist");

        let err = resolve_selected_tests(&["nonexistent".to_string()]).unwrap_err();
        assert_eq!(err.exit_code(), EXIT_USAGE);
    }

    #[test]
    fn summary_table_counts_and_formats_outcomes() {
        let summary = TestSummary {
            outcomes: vec![
                TestOutcome {
                    name: "boot".to_string(),
                    status: TestStatus::Pass,
                    duration: Duration::from_millis(1250),
                    detail: "saw login prompt".to_string(),
                },
                TestOutcome {
                    name: "login".to_string(),
                    status: TestStatus::Skip,
                    duration: Duration::from_millis(5),
                    detail: "credentials not set".to_string(),
                },
                TestOutcome {
                    name: "ssh".to_string(),
                    status: TestStatus::Fail,
                    duration: Duration::from_secs(5),
                    detail: "sshd not listening".to_string(),
                },
            ],
        };
        assert_eq!(summary.passed(), 1);
        assert_eq!(summary.skipped(), 1);
        assert_eq!(summary.failed(), 1);
        let rendered = summary.format_table();
        assert!(rendered.contains("PASS"));
        assert!(rendered.contains("SKIP"));
        assert!(rendered.contains("FAIL"));
        assert!(rendered.contains("Total: 1 passed, 1 failed, 1 skipped (3 run)"));
    }

    #[test]
    fn sha256_matches_fips_180_4_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }

    #[test]
    fn provision_ssh_key_writes_setup_conf_once_on_fat32_image() {
        let dir = env::temp_dir().join(format!(
            "ferrite-fat-prov-{}-{}",
            std::process::id(),
            TEST_RUN_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).expect("create temp dir");
        let img = dir.join("disk.img");

        // 40 MiB MBR disk with one aligned 36 MiB FAT32 partition.
        let total_blocks = (40 * 1024 * 1024) / SECTOR_SIZE;
        let part_start = 2048u64;
        let part_blocks = (36 * 1024 * 1024) / SECTOR_SIZE;
        let f = File::create(&img).expect("create disk");
        f.set_len(total_blocks * SECTOR_SIZE).expect("size disk");
        drop(f);

        let whole = FileSliceBlockDevice::open_whole(&img).expect("open whole");
        write_mbr(
            &whole,
            &[MbrPartition {
                bootable: true,
                kind: MBR_TYPE_FAT32_LBA,
                start: part_start,
                blocks: part_blocks,
            }],
            Some(0x1234_5678),
        )
        .expect("write mbr");

        let part = FileSliceBlockDevice::open_range(&img, part_start, part_blocks).expect("part");
        mkfs(
            std::sync::Arc::new(part),
            &MkfsOptions {
                label: "BOOT",
                ..MkfsOptions::default()
            },
        )
        .expect("mkfs fat32");

        let (_priv_key, pub_key) =
            generate_ephemeral_ed25519_key(&dir, "unit_key").expect("generate ed25519 key");
        let pub_text = fs::read_to_string(&pub_key).expect("read pub key");

        let wrote = provision_ssh_key_if_unconfigured(&img, "ferritetest", &pub_text)
            .expect("provision first time");
        assert!(wrote);

        let wrote_again = provision_ssh_key_if_unconfigured(&img, "ferritetest", &pub_text)
            .expect("skip second time");
        assert!(!wrote_again);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn execute_rejects_missing_explicit_non_default_image_immediately() {
        let dir = env::temp_dir().join(format!(
            "ferrite-missing-img-{}-{}",
            std::process::id(),
            TEST_RUN_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let repo = dir.join("repo");
        let target = dir.join("target");
        fs::create_dir_all(repo.join("third_party/firmware")).expect("firmware dir");
        fs::create_dir_all(&target).expect("target dir");
        let paths = WorkspacePaths::new(&repo, &target);
        fs::write(paths.kernel_image(), b"fake-kernel").expect("kernel");
        fs::write(paths.dtb_file(), b"fake-dtb").expect("dtb");
        fs::write(paths.system_image(), b"fake-initrd").expect("initrd");

        let missing = dir.join("explicit-missing.img");
        let opts = TestOptions {
            image: missing.clone(),
            list: false,
            timeout_secs: 2,
            keep_artifacts: false,
            tests: vec!["boot".to_string()],
        };
        let err = execute(&paths, &opts).unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("disk image not found") && msg.contains("explicit-missing.img"),
            "expected missing disk image error, got: {msg}"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn boot_and_screenshot_use_temporary_disk_copy_without_mutating_original() {
        let dir = env::temp_dir().join(format!(
            "ferrite-disk-copy-{}-{}",
            std::process::id(),
            TEST_RUN_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let repo = dir.join("repo");
        let target = dir.join("target");
        let run_dir = dir.join("run");
        fs::create_dir_all(&repo).expect("repo dir");
        fs::create_dir_all(&target).expect("target dir");
        fs::create_dir_all(&run_dir).expect("run dir");
        let paths = WorkspacePaths::new(&repo, &target);

        // 1. Missing default image is allowed as None for optional-disk tests.
        let default_opts = TestOptions {
            image: paths.disk_image(),
            list: false,
            timeout_secs: 5,
            keep_artifacts: false,
            tests: vec!["boot".to_string()],
        };
        let default_ctx = LiveTestContext {
            paths: &paths,
            opts: &default_opts,
            qemu_bin: PathBuf::from("qemu-pi4"),
            run_dir: run_dir.clone(),
            explicit_selection: true,
        };
        assert!(
            default_ctx
                .copy_optional_disk_for_test("boot")
                .expect("missing default allowed")
                .is_none()
        );

        // 2. Missing explicit non-default image is rejected.
        let missing_opts = TestOptions {
            image: dir.join("missing-explicit.img"),
            list: false,
            timeout_secs: 5,
            keep_artifacts: false,
            tests: vec!["screenshot".to_string()],
        };
        let missing_ctx = LiveTestContext {
            paths: &paths,
            opts: &missing_opts,
            qemu_bin: PathBuf::from("qemu-pi4"),
            run_dir: run_dir.clone(),
            explicit_selection: true,
        };
        let err = missing_ctx
            .copy_optional_disk_for_test("screenshot")
            .unwrap_err();
        assert!(err.to_string().contains("disk image not found"));

        // 3. Existing image is copied into run_dir so mutations never alter the original.
        let orig_img = paths.disk_image();
        let orig_bytes = b"ORIGINAL-FERRITE-IMAGE-BYTES".to_vec();
        fs::write(&orig_img, &orig_bytes).expect("write original disk");
        let existing_opts = TestOptions {
            image: orig_img.clone(),
            list: false,
            timeout_secs: 5,
            keep_artifacts: false,
            tests: vec!["boot".to_string(), "screenshot".to_string()],
        };
        let existing_ctx = LiveTestContext {
            paths: &paths,
            opts: &existing_opts,
            qemu_bin: PathBuf::from("qemu-pi4"),
            run_dir: run_dir.clone(),
            explicit_selection: true,
        };

        for test_name in ["boot", "screenshot"] {
            let copy_path = existing_ctx
                .copy_optional_disk_for_test(test_name)
                .expect("copy disk")
                .expect("copy path");
            assert_ne!(copy_path, orig_img);
            assert!(copy_path.starts_with(&run_dir));
            assert_eq!(fs::read(&copy_path).expect("read copy"), orig_bytes);

            // Simulate guest writes to the attached disk image.
            fs::write(&copy_path, b"MUTATED-BY-GUEST-BOOT").expect("mutate copy");
            assert_eq!(
                fs::read(&orig_img).expect("read original after mutation"),
                orig_bytes
            );
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_malicious_usernames_and_unsafe_marker_tokens() {
        let dir = env::temp_dir().join(format!(
            "ferrite-inject-{}-{}",
            std::process::id(),
            TEST_RUN_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).expect("create temp dir");

        for bad_user in [
            "-oProxyCommand=id",
            "alice; rm -rf /",
            "root",
            "admin",
            "Alice",
            "alice\nbob",
            "",
        ] {
            let ssh_err = run_ssh_command(
                2222,
                bad_user,
                Path::new("/dev/null"),
                "echo ok",
                Duration::from_secs(1),
            )
            .unwrap_err();
            assert!(
                matches!(ssh_err, XtaskError::Config { .. }),
                "run_ssh_command must reject {bad_user:?} as Config error, got: {ssh_err}"
            );

            let scp_err = run_scp_roundtrip(
                2222,
                bad_user,
                Path::new("/dev/null"),
                &dir,
                Duration::from_secs(1),
            )
            .unwrap_err();
            assert!(
                matches!(scp_err, XtaskError::Config { .. }),
                "run_scp_roundtrip must reject {bad_user:?} as Config error, got: {scp_err}"
            );

            let bad_creds = SerialCredentials {
                user: bad_user.to_string(),
                password: "password123".to_string(),
            };
            let persist_err = run_persist_sequence(
                |_| panic!("spawn_session must not be called for invalid username"),
                &bad_creds,
                "safe-token_1.0",
                Duration::from_secs(1),
            )
            .unwrap_err();
            assert!(
                matches!(persist_err, XtaskError::Config { .. }),
                "run_persist_sequence must reject {bad_user:?} as Config error, got: {persist_err}"
            );
        }

        let good_creds = SerialCredentials {
            user: "alice".to_string(),
            password: "password123".to_string(),
        };
        for bad_token in [
            "",
            "tok\x27 ; rm -rf /",
            "tok with space",
            "tok\"quote",
            "tok\nnewline",
            "tok$(id)",
            "tok`id`",
            "tok\x07bell",
        ] {
            let err = run_persist_sequence(
                |_| panic!("spawn_session must not be called for unsafe marker_token"),
                &good_creds,
                bad_token,
                Duration::from_secs(1),
            )
            .unwrap_err();
            assert!(
                matches!(err, XtaskError::Config { .. }),
                "run_persist_sequence must reject unsafe marker_token {bad_token:?}, got: {err}"
            );
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn serial_credentials_and_ssh_user_validation_and_option_terminators() {
        assert!(
            SerialCredentials::from_values(None, Some("secret"))
                .expect("missing user")
                .is_none()
        );
        assert!(
            SerialCredentials::from_values(Some("alice"), None)
                .expect("missing password")
                .is_none()
        );
        let ok = SerialCredentials::from_values(Some("alice"), Some("secret"))
            .expect("valid credentials")
            .expect("some");
        assert_eq!(ok.user, "alice");

        for bad in ["-oProxyCommand=id", "alice; rm -rf /", "root", "admin"] {
            assert!(matches!(
                SerialCredentials::from_values(Some(bad), Some("secret")),
                Err(XtaskError::Config { .. })
            ));
            assert!(matches!(
                resolve_ssh_test_user(Some(bad)),
                Err(XtaskError::Config { .. })
            ));
        }

        assert_eq!(
            resolve_ssh_test_user(None).expect("default ssh user"),
            DEFAULT_EPHEMERAL_TEST_USER
        );
        assert!(valid_marker_token("ferrite-persist_1.0"));
        assert!(!valid_marker_token("bad'token"));
        assert!(!valid_marker_token("bad token"));

        let ssh_args = build_ssh_command_args(
            2222,
            "alice",
            Path::new("/tmp/id_ed25519"),
            "echo ok",
            Duration::from_secs(5),
        )
        .expect("ssh args");
        let ssh_strings: Vec<String> = ssh_args
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        let dash_pos = ssh_strings
            .iter()
            .position(|a| a == "--")
            .expect("ssh -- terminator");
        assert_eq!(ssh_strings[dash_pos + 1], "alice@127.0.0.1");
        assert_eq!(ssh_strings[dash_pos + 2], "echo ok");

        let scp_args = build_scp_args(
            2222,
            Path::new("/tmp/id_ed25519"),
            std::ffi::OsStr::new("/tmp/src.bin"),
            std::ffi::OsStr::new("alice@127.0.0.1:/tmp/dst.bin"),
        );
        let scp_strings: Vec<String> = scp_args
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        let scp_dash = scp_strings
            .iter()
            .position(|a| a == "--")
            .expect("scp -- terminator");
        assert_eq!(scp_strings[scp_dash + 1], "/tmp/src.bin");
        assert_eq!(scp_strings[scp_dash + 2], "alice@127.0.0.1:/tmp/dst.bin");
    }

    fn create_test_fat32_mbr_image(img: &Path) {
        let total_blocks = (40 * 1024 * 1024) / SECTOR_SIZE;
        let part_start = 2048u64;
        let part_blocks = (36 * 1024 * 1024) / SECTOR_SIZE;
        let f = File::create(img).expect("create disk");
        f.set_len(total_blocks * SECTOR_SIZE).expect("size disk");
        drop(f);

        let whole = FileSliceBlockDevice::open_whole(img).expect("open whole");
        write_mbr(
            &whole,
            &[MbrPartition {
                bootable: true,
                kind: MBR_TYPE_FAT32_LBA,
                start: part_start,
                blocks: part_blocks,
            }],
            Some(0x1234_5678),
        )
        .expect("write mbr");

        let part = FileSliceBlockDevice::open_range(img, part_start, part_blocks).expect("part");
        mkfs(
            std::sync::Arc::new(part),
            &MkfsOptions {
                label: "BOOT",
                ..MkfsOptions::default()
            },
        )
        .expect("mkfs fat32");
    }

    #[test]
    fn test_ssh_rejects_already_configured_image_without_key_env() {
        let dir = env::temp_dir().join(format!(
            "ferrite-ssh-configured-{}-{}",
            std::process::id(),
            TEST_RUN_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let repo = dir.join("repo");
        let target = dir.join("target");
        let run_dir = dir.join("run");
        fs::create_dir_all(&repo).expect("repo");
        fs::create_dir_all(&target).expect("target");
        fs::create_dir_all(&run_dir).expect("run");

        let img = target.join("ferrite.img");
        create_test_fat32_mbr_image(&img);
        let (_priv_k, pub_k) = generate_ephemeral_ed25519_key(&dir, "preexisting").expect("keygen");
        let pub_text = fs::read_to_string(&pub_k).expect("read pub");
        assert!(
            provision_ssh_key_if_unconfigured(&img, "ferritetest", &pub_text)
                .expect("initial provision")
        );

        let paths = WorkspacePaths::new(&repo, &target);
        let opts = TestOptions {
            image: img,
            list: false,
            timeout_secs: 2,
            keep_artifacts: false,
            tests: vec!["ssh".to_string()],
        };
        let ctx = LiveTestContext {
            paths: &paths,
            opts: &opts,
            qemu_bin: PathBuf::from("/nonexistent-qemu-must-not-run"),
            run_dir,
            explicit_selection: true,
        };

        let err = ctx.test_ssh(Duration::from_secs(2)).unwrap_err();
        match &err {
            XtaskError::Config { field, reason } => {
                assert_eq!(field, ENV_TEST_SSH_KEY);
                assert!(
                    reason.contains("already configured") && reason.contains(ENV_TEST_SSH_KEY),
                    "unexpected reason: {reason}"
                );
            }
            other => panic!("expected Config error for {ENV_TEST_SSH_KEY}, got: {other}"),
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolve_or_provision_ssh_key_handles_done_marker_and_explicit_key() {
        let dir = env::temp_dir().join(format!(
            "ferrite-ssh-done-{}-{}",
            std::process::id(),
            TEST_RUN_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let run_dir = dir.join("run");
        fs::create_dir_all(&run_dir).expect("run dir");
        let img = dir.join("done.img");
        create_test_fat32_mbr_image(&img);

        // Write /boot/setup.conf.done onto the FAT32 boot partition.
        let part_start = 2048u64;
        let part_blocks = (36 * 1024 * 1024) / SECTOR_SIZE;
        let part = FileSliceBlockDevice::open_range(&img, part_start, part_blocks).expect("part");
        let fat = Fat::<TestLock>::mount(std::sync::Arc::new(part), MountOptions::default())
            .expect("mount fat");
        let root = fat.root();
        let ino = fat
            .create(
                root,
                SETUP_CONF_DONE_NAME,
                NewNode {
                    mode: 0o600,
                    uid: 0,
                    gid: 0,
                    now: 0,
                },
            )
            .expect("create setup.conf.done");
        fat.write(ino, 0, b"user = alice\n", 0)
            .expect("write setup.conf.done");
        fat.sync().expect("sync");
        fat.unmount().expect("unmount");

        let err = resolve_or_provision_ssh_key(&img, "alice", &run_dir, None).unwrap_err();
        assert!(matches!(err, XtaskError::Config { ref field, .. } if field == ENV_TEST_SSH_KEY));

        let existing_key = dir.join("existing_ed25519");
        fs::write(&existing_key, b"fake-key").expect("write key");
        let resolved = resolve_or_provision_ssh_key(&img, "alice", &run_dir, Some(&existing_key))
            .expect("explicit key accepted");
        assert_eq!(resolved, existing_key);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn strip_ansi_escapes_handles_shell_csi_osc_and_utf8() {
        assert_eq!(
            strip_ansi_escapes("\x1b[?2004l\x1b[?25h/home/testuser\r"),
            "/home/testuser\r"
        );
        assert_eq!(
            strip_ansi_escapes("\x1b]0;ferrite\x07\x1b[32m/root\x1b[0m"),
            "/root"
        );
        assert_eq!(strip_ansi_escapes("\x1bé/home"), "é/home");
    }
}
