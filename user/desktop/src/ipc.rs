//! IPC helpers for init power requests, system telemetry probes and process launching.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::net::Ipv4Addr;
use core::time::Duration;

use fe_ulib::abi::net::{NETIF_LINK, NETIF_LOOPBACK, NETIF_UP};
use fe_ulib::abi::process::WNOHANG;
use fe_ulib::io::{Read, Write};
use fe_ulib::net::{self, LocalStream};
use fe_ulib::process::{self, Command};
use fe_ulib::sys;
use fe_ulib::time::SystemTime;

/// Default local socket name where `/bin/init` accepts power commands.
pub const INIT_CONTROL_SOCKET: &str = "init";

/// Timeout for sending a power request to `init` and reading its single-line reply.
const INIT_SOCKET_TIMEOUT: Duration = Duration::from_secs(3);

/// Power and session transition actions offered by the desktop.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PowerAction {
    /// Lock the active session immediately.
    Lock,
    /// End the active graphical session and return to the greeter.
    Logout,
    /// Restart the machine through `init`.
    Reboot,
    /// Shut down and power off the machine through `init`.
    PowerOff,
}

impl PowerAction {
    /// Short button label in sentence case.
    pub const fn label(self) -> &'static str {
        match self {
            PowerAction::Lock => "Lock",
            PowerAction::Logout => "Log out",
            PowerAction::Reboot => "Restart",
            PowerAction::PowerOff => "Power off",
        }
    }

    /// One-line explanation shown in the power dialog.
    pub const fn description(self) -> &'static str {
        match self {
            PowerAction::Lock => "Locks the screen and keeps running programs open.",
            PowerAction::Logout => "Closes all windows and returns to the sign-in screen.",
            PowerAction::Reboot => "Closes all programs and restarts this computer.",
            PowerAction::PowerOff => "Closes all programs and turns off this computer.",
        }
    }

    /// Icon name from `fe-theme`.
    pub const fn icon(self) -> &'static str {
        match self {
            PowerAction::Lock => "lock",
            PowerAction::Logout => "log-out",
            PowerAction::Reboot => "restart",
            PowerAction::PowerOff => "power",
        }
    }

    /// Protocol verb sent over the `init` control socket, if applicable.
    pub const fn init_verb(self) -> Option<&'static str> {
        match self {
            PowerAction::Reboot => Some("reboot"),
            PowerAction::PowerOff => Some("poweroff"),
            PowerAction::Lock | PowerAction::Logout => None,
        }
    }
}

/// Sends `"poweroff"` or `"reboot"` to the `init` local socket and checks for `"ok"`.
pub fn send_init_power(socket_name: &str, action: PowerAction) -> Result<(), String> {
    let Some(verb) = action.init_verb() else {
        return Err(String::from("action is not handled by init"));
    };
    let mut stream = LocalStream::connect(socket_name)
        .map_err(|e| format!("cannot connect to {socket_name}: {e}"))?;
    let _ = stream.set_read_timeout(Some(INIT_SOCKET_TIMEOUT));
    let _ = stream.set_write_timeout(Some(INIT_SOCKET_TIMEOUT));

    let line = format!("{verb}\n");
    stream
        .write_all(line.as_bytes())
        .map_err(|e| format!("write to {socket_name} failed: {e}"))?;

    let mut buf = [0u8; 256];
    let mut reply = Vec::new();
    while reply.len() < 1024 {
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                reply.extend_from_slice(&buf[..n]);
                if reply.contains(&b'\n') {
                    break;
                }
            }
            Err(e) => return Err(format!("read from {socket_name} failed: {e}")),
        }
    }
    let text = core::str::from_utf8(&reply)
        .unwrap_or("")
        .lines()
        .last()
        .unwrap_or("")
        .trim();
    if text == "ok" {
        Ok(())
    } else if let Some(reason) = text.strip_prefix("error") {
        let detail = reason.trim();
        if detail.is_empty() {
            Err(String::from("init refused the request"))
        } else {
            Err(detail.to_string())
        }
    } else {
        Err(format!("unexpected reply from {socket_name}"))
    }
}

/// Summary of the primary non-loopback network interface.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NetworkStatus {
    /// Interface name such as `eth0`.
    pub interface: String,
    /// True when a carrier link is up and the interface is enabled.
    pub connected: bool,
    /// Assigned IPv4 address when available.
    pub ipv4: Option<Ipv4Addr>,
}

impl NetworkStatus {
    /// Short label displayed in tooltips and quick settings.
    pub fn summary(&self) -> String {
        if self.connected {
            if let Some(ip) = self.ipv4 {
                format!("Connected ({ip})")
            } else {
                String::from("Connected")
            }
        } else {
            String::from("Disconnected")
        }
    }
}

/// CPU utilization and thermal telemetry snapshot.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SystemMetrics {
    /// Aggregate CPU load in integer percent (`0..=100`).
    pub cpu_percent: u8,
    /// SoC temperature in tenths of a degree Celsius (`None` when unavailable).
    pub temp_tenths_c: Option<i32>,
    /// True when firmware reports thermal or voltage throttling.
    pub throttled: bool,
}

impl SystemMetrics {
    /// Whole degrees Celsius rounded to nearest integer.
    pub fn temp_celsius_rounded(self) -> Option<i32> {
        self.temp_tenths_c.map(|t| (t + 5) / 10)
    }

    /// True when temperature reaches the warning threshold (75 C) or throttling is active.
    pub fn is_warm(self) -> bool {
        self.throttled || self.temp_tenths_c.is_some_and(|t| t >= 750)
    }

    /// True when temperature reaches the critical threshold (85 C).
    pub fn is_hot(self) -> bool {
        self.temp_tenths_c.is_some_and(|t| t >= 850)
    }
}

/// Combined status snapshot polled periodically by the desktop bar and greeter.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SystemSnapshot {
    /// Current wall-clock UTC seconds since the Unix epoch.
    pub unix_secs: i64,
    /// Primary network status.
    pub network: NetworkStatus,
    /// CPU and thermal metrics.
    pub metrics: SystemMetrics,
    /// Machine hostname.
    pub hostname: String,
}

impl Default for SystemSnapshot {
    fn default() -> SystemSnapshot {
        SystemSnapshot {
            unix_secs: 0,
            network: NetworkStatus::default(),
            metrics: SystemMetrics::default(),
            hostname: String::from("ferrite"),
        }
    }
}

/// Source of live clock, network and hardware telemetry.
pub trait SystemProbe {
    /// Collects a fresh [`SystemSnapshot`].
    fn sample(&mut self) -> SystemSnapshot;
}

/// Live OS probe backed by `fe-ulib` system and network calls.
#[derive(Clone, Debug, Default)]
pub struct LiveSystemProbe {
    prev_busy: u64,
    prev_idle: u64,
    have_cpu_sample: bool,
}

impl LiveSystemProbe {
    /// Creates a new live probe.
    pub fn new() -> LiveSystemProbe {
        LiveSystemProbe::default()
    }
}

impl SystemProbe for LiveSystemProbe {
    fn sample(&mut self) -> SystemSnapshot {
        let unix_secs = SystemTime::now().unix_nanos() / 1_000_000_000;
        let hostname = sys::uname()
            .map(|u| u.hostname)
            .unwrap_or_else(|_| String::from("ferrite"));

        let mut metrics = SystemMetrics::default();
        if let Ok(info) = sys::info() {
            let busy: u64 = info.cpu_busy_ns.iter().copied().sum();
            let idle: u64 = info.cpu_idle_ns.iter().copied().sum();
            if self.have_cpu_sample {
                let d_busy = busy.saturating_sub(self.prev_busy);
                let d_idle = idle.saturating_sub(self.prev_idle);
                let total = d_busy.saturating_add(d_idle);
                if let Some(raw_pct) = d_busy.saturating_mul(100).checked_div(total) {
                    metrics.cpu_percent = raw_pct.min(100) as u8;
                }
            }
            self.prev_busy = busy;
            self.prev_idle = idle;
            self.have_cpu_sample = true;
            if info.temp_milli_c > 0 {
                metrics.temp_tenths_c = Some(info.temp_milli_c / 100);
            }
            metrics.throttled = (info.throttled & 0x5) != 0;
        }

        let mut network = NetworkStatus::default();
        if let Ok(ifaces) = net::interfaces() {
            for iface in ifaces {
                if (iface.flags & NETIF_LOOPBACK) != 0 {
                    continue;
                }
                let name = fe_ulib::abi::sys::text(&iface.name).to_string();
                let up = (iface.flags & NETIF_UP) != 0;
                let link = (iface.flags & NETIF_LINK) != 0;
                let ip = Ipv4Addr::from(iface.ip);
                let ipv4 = if ip.is_unspecified() { None } else { Some(ip) };
                network = NetworkStatus {
                    interface: name,
                    connected: up && link,
                    ipv4,
                };
                if network.connected {
                    break;
                }
            }
        }

        SystemSnapshot {
            unix_secs,
            network,
            metrics,
            hostname,
        }
    }
}

/// Deterministic telemetry probe for headless tests.
#[derive(Clone, Debug)]
pub struct MockSystemProbe {
    /// Snapshot returned by [`SystemProbe::sample`].
    pub snapshot: SystemSnapshot,
}

impl MockSystemProbe {
    /// Creates a mock probe initialized with `snapshot`.
    pub fn new(snapshot: SystemSnapshot) -> MockSystemProbe {
        MockSystemProbe { snapshot }
    }
}

impl SystemProbe for MockSystemProbe {
    fn sample(&mut self) -> SystemSnapshot {
        self.snapshot.clone()
    }
}

/// Spawns applications requested by the launcher, bar or desktop context menu.
pub trait CommandLauncher {
    /// Launches `exec_line` (command plus space-separated arguments).
    fn launch(&mut self, exec_line: &str) -> Result<u32, String>;

    /// Launches `program` with pre-split `args` directly without string re-parsing.
    fn launch_argv(&mut self, program: &str, args: &[String]) -> Result<u32, String> {
        if program.is_empty() || program.bytes().any(|b| b < 0x20 || b == 0x7f) {
            return Err(String::from("empty or invalid program"));
        }
        if args
            .iter()
            .any(|a| a.bytes().any(|b| b < 0x20 || b == 0x7f))
        {
            return Err(String::from("invalid control character in argument"));
        }
        let mut line = String::from(program);
        for arg in args {
            line.push(' ');
            line.push_str(arg);
        }
        self.launch(&line)
    }

    /// Reaps any terminated child processes without blocking.
    fn reap(&mut self) {}
}

/// Live OS process launcher backed by `fe_ulib::process::Command`.
#[derive(Clone, Debug, Default)]
pub struct ProcessLauncher;

impl CommandLauncher for ProcessLauncher {
    fn launch(&mut self, exec_line: &str) -> Result<u32, String> {
        let Some((program, args)) = split_exec_line(exec_line) else {
            return Err(String::from("empty or invalid command"));
        };
        self.launch_argv(&program, &args)
    }

    fn launch_argv(&mut self, program: &str, args: &[String]) -> Result<u32, String> {
        if program.is_empty() || program.bytes().any(|b| b < 0x20 || b == 0x7f) {
            return Err(String::from("empty or invalid program"));
        }
        if args
            .iter()
            .any(|a| a.bytes().any(|b| b < 0x20 || b == 0x7f))
        {
            return Err(String::from("invalid control character in argument"));
        }
        let mut cmd = Command::new(program);
        cmd.args(args.iter().map(String::as_str));
        let child = cmd
            .spawn()
            .map_err(|e| format!("failed to start {program}: {e}"))?;
        Ok(child.id())
    }

    fn reap(&mut self) {
        while let Ok(Some(_)) = process::wait_any(WNOHANG) {}
    }
}

/// Recording launcher for headless and unit tests.
#[derive(Clone, Debug, Default)]
pub struct MockLauncher {
    /// Every command line requested through [`CommandLauncher::launch`] or [`CommandLauncher::launch_argv`].
    pub launched: Vec<String>,
    /// Exact structured `(program, args)` invocations recorded without re-splitting.
    pub launched_argv: Vec<(String, Vec<String>)>,
    next_pid: u32,
}

impl MockLauncher {
    /// Creates an empty recording launcher.
    pub fn new() -> MockLauncher {
        MockLauncher {
            launched: Vec::new(),
            launched_argv: Vec::new(),
            next_pid: 100,
        }
    }
}

impl CommandLauncher for MockLauncher {
    fn launch(&mut self, exec_line: &str) -> Result<u32, String> {
        let Some((program, args)) = split_exec_line(exec_line) else {
            return Err(String::from("invalid command"));
        };
        self.launched.push(exec_line.to_string());
        self.launched_argv.push((program, args));
        self.next_pid = self.next_pid.saturating_add(1);
        Ok(self.next_pid)
    }

    fn launch_argv(&mut self, program: &str, args: &[String]) -> Result<u32, String> {
        if program.is_empty() || program.bytes().any(|b| b < 0x20 || b == 0x7f) {
            return Err(String::from("invalid program"));
        }
        if args
            .iter()
            .any(|a| a.bytes().any(|b| b < 0x20 || b == 0x7f))
        {
            return Err(String::from("invalid control character in argument"));
        }
        let mut summary = program.to_string();
        for a in args {
            summary.push(' ');
            summary.push_str(a);
        }
        self.launched.push(summary);
        self.launched_argv
            .push((program.to_string(), args.to_vec()));
        self.next_pid = self.next_pid.saturating_add(1);
        Ok(self.next_pid)
    }
}

/// Splits an application `exec` command line into `(program, args)` while rejecting ASCII control
/// bytes (`< 0x20` or `0x7f`). Supports single and double quoting without shell expansion.
pub fn split_exec_line(line: &str) -> Option<(String, Vec<String>)> {
    if line.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return None;
    }
    let mut parts: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut have_token = false;

    for ch in line.chars() {
        match ch {
            '\'' if !in_double => {
                in_single = !in_single;
                have_token = true;
            }
            '"' if !in_single => {
                in_double = !in_double;
                have_token = true;
            }
            ' ' if !in_single && !in_double => {
                if have_token {
                    parts.push(core::mem::take(&mut current));
                    have_token = false;
                }
            }
            other => {
                current.push(other);
                have_token = true;
            }
        }
    }
    if in_single || in_double {
        return None;
    }
    if have_token {
        parts.push(current);
    }
    if parts.is_empty() || parts[0].is_empty() {
        return None;
    }
    let program = parts.remove(0);
    Some((program, parts))
}
