//! Service configuration parsing, dependency-ordered supervision, backoff, and shutdown.

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::time::Duration;

use fe_ulib::Errno;
use fe_ulib::abi::process::WaitStatus;
use fe_ulib::fs;
use fe_ulib::io::{PipeReader, Read};
use fe_ulib::poll::{self, POLLIN, PollFd};
use fe_ulib::signal::{SIGKILL, SIGTERM};
use fe_users::Database;
use fe_util::config::Config;
use fe_util::text::shell;

use crate::log::{self, InitLog, MAX_LOG_BYTES, RotatingLog};
use crate::setup::{self, SystemSettings};
use crate::sys::{SpawnRequest, System};

/// Directory containing active service definitions.
pub const SERVICES_DIR: &str = "/etc/services";
/// Directory containing rotating service log files.
pub const LOGS_DIR: &str = "/var/log";
/// Grace period between `SIGTERM` and `SIGKILL` when stopping a service.
pub const STOP_GRACE_PERIOD: Duration = Duration::from_secs(5);
/// Extra time allowed for the kernel to reap a process after `SIGKILL`.
pub const KILL_REAP_PERIOD: Duration = Duration::from_secs(1);
/// Continuous runtime required before resetting the rapid-crash counter.
pub const HEALTHY_UPTIME: Duration = Duration::from_secs(60);
/// Maximum consecutive rapid crashes before giving up on automatic restarts.
pub const MAX_RAPID_CRASHES: u32 = 5;
/// Backoff delays (in seconds) applied on consecutive rapid crashes.
const BACKOFF_SECS: &[u64] = &[1, 2, 4, 8, 16, 30];
/// Short pause before respawning a tty login service after a clean logout.
const TTY_CLEAN_RESTART_DELAY: Duration = Duration::from_millis(200);

/// Restart policy configured in a service `.conf` file.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RestartPolicy {
    /// Always restart when the service exits, unless stopped explicitly.
    Always,
    /// Restart only on non-zero exit status or signal termination.
    #[default]
    OnFailure,
    /// Never restart automatically.
    Never,
}

impl RestartPolicy {
    /// Parses `always`, `on-failure`, or `never`.
    pub fn parse(text: &str) -> Option<Self> {
        match text.trim().to_ascii_lowercase().as_str() {
            "always" => Some(Self::Always),
            "on-failure" | "on_failure" => Some(Self::OnFailure),
            "never" | "no" => Some(Self::Never),
            _ => None,
        }
    }

    /// Canonical string representation.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Always => "always",
            Self::OnFailure => "on-failure",
            Self::Never => "never",
        }
    }
}

/// Runtime lifecycle state of a supervised service.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServiceState {
    /// Enabled but not currently running.
    Stopped,
    /// Running with an active child process.
    Running,
    /// Waiting for its restart backoff timer to expire.
    Backoff,
    /// Sent `SIGTERM` and waiting for process exit before `SIGKILL`.
    Stopping,
    /// Failed to start or exceeded the rapid-crash restart limit.
    Failed,
    /// Disabled in configuration and not running.
    Disabled,
}

impl ServiceState {
    /// Short lowercase status name printed in `service list` and `service status`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Stopped => "stopped",
            Self::Running => "running",
            Self::Backoff => "backoff",
            Self::Stopping => "stopping",
            Self::Failed => "failed",
            Self::Disabled => "disabled",
        }
    }
}

/// Validated service name check matching `user/sysutils/src/system/control.rs`.
pub fn valid_service_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && !name.starts_with('-')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b'@'))
}

/// Parsed specification of one service from `/etc/services/<name>.conf`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServiceConfig {
    /// Service name derived from the filename stem.
    pub name: String,
    /// Executable path.
    pub program: String,
    /// Arguments passed after `argv[0]`.
    pub args: Vec<String>,
    /// Target account name (`"root"` by default).
    pub user: String,
    /// Restart policy.
    pub restart: RestartPolicy,
    /// Services that should be started before this service.
    pub after: Vec<String>,
    /// Whether the service starts automatically at boot.
    pub enabled: bool,
    /// Optional terminal device path attached as stdin/stdout/stderr.
    pub tty: Option<String>,
    /// Service-specific environment variables.
    pub environment: BTreeMap<String, String>,
    /// Optional scheduling priority (`-10..=10`).
    pub nice: Option<i32>,
}

impl ServiceConfig {
    /// Parses one service configuration text in `key = value` format.
    pub fn parse(name: &str, text: &str) -> core::result::Result<Self, String> {
        if !valid_service_name(name) {
            return Err(format!("invalid service name '{name}'"));
        }
        let cfg = Config::parse(text);
        if let Some(err) = cfg.errors().first() {
            return Err(format!("line {}: {}", err.line, err.message));
        }

        let exec_raw = cfg
            .get("exec")
            .ok_or_else(|| String::from("missing required key 'exec'"))?;
        let words = shell::split(exec_raw).map_err(|e| format!("invalid exec command: {e}"))?;
        let (program, args) = match words.split_first() {
            Some((prog, rest)) if !prog.is_empty() => (prog.clone(), rest.to_vec()),
            _ => return Err(String::from("exec command is empty")),
        };

        let user = cfg.str_or("user", "root").trim().to_string();
        if user.is_empty() {
            return Err(String::from("user cannot be empty"));
        }

        let restart = match cfg.get("restart") {
            Some(val) => RestartPolicy::parse(val)
                .ok_or_else(|| format!("invalid restart policy '{val}'"))?,
            None => RestartPolicy::OnFailure,
        };

        let mut after = Vec::new();
        if let Some(raw_after) = cfg.get("after") {
            for item in raw_after.split(|c: char| c == ',' || c.is_ascii_whitespace()) {
                let dep = item.trim();
                if dep.is_empty() || dep == name {
                    continue;
                }
                if !valid_service_name(dep) {
                    return Err(format!("invalid dependency name '{dep}'"));
                }
                if !after.iter().any(|existing| existing == dep) {
                    after.push(String::from(dep));
                }
            }
        }

        let enabled = match cfg.get("enabled") {
            Some(raw) => cfg
                .get_bool("enabled")
                .ok_or_else(|| format!("invalid enabled value '{raw}'"))?,
            None => true,
        };

        let tty = cfg
            .get("tty")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from);

        let mut environment = BTreeMap::new();
        if let Some(raw_env) = cfg.get("environment") {
            let pairs = shell::split(raw_env).map_err(|e| format!("invalid environment: {e}"))?;
            for pair in pairs {
                let Some((k, v)) = pair.split_once('=') else {
                    return Err(format!("environment entry '{pair}' is missing '='"));
                };
                if k.is_empty() {
                    return Err(String::from("environment key cannot be empty"));
                }
                environment.insert(String::from(k), String::from(v));
            }
        }

        let nice = match cfg.get("nice") {
            Some(raw) => {
                let val: i64 = cfg
                    .get_int("nice")
                    .ok_or_else(|| format!("invalid nice value '{raw}'"))?;
                if !(-10..=10).contains(&val) {
                    return Err(format!("nice value {val} out of range -10..=10"));
                }
                Some(val as i32)
            }
            None => None,
        };

        Ok(Self {
            name: String::from(name),
            program,
            args,
            user,
            restart,
            after,
            enabled,
            tty,
            environment,
            nice,
        })
    }
}

/// Runtime state and bookkeeping for one supervised service.
struct ServiceEntry {
    config: ServiceConfig,
    config_path: String,
    state: ServiceState,
    pid: Option<u32>,
    started_at: Option<Duration>,
    restarts: u32,
    rapid_crashes: u32,
    next_restart_at: Option<Duration>,
    stop_deadline: Option<Duration>,
    kill_deadline: Option<Duration>,
    kill_sent: bool,
    stop_then_restart: bool,
    restart_seq: u64,
    pending_restart_seq: Option<u64>,
    last_restart_result: Option<(u64, core::result::Result<(), String>)>,
    boot_attempted: bool,
    last_exit: Option<String>,
    log_pipe: Option<PipeReader>,
    log_file: RotatingLog,
}

impl ServiceEntry {
    fn new(config: ServiceConfig, config_path: String, log_path: String, log_limit: u64) -> Self {
        let initial_state = if config.enabled {
            ServiceState::Stopped
        } else {
            ServiceState::Disabled
        };
        Self {
            config,
            config_path,
            state: initial_state,
            pid: None,
            started_at: None,
            restarts: 0,
            rapid_crashes: 0,
            next_restart_at: None,
            stop_deadline: None,
            kill_deadline: None,
            kill_sent: false,
            stop_then_restart: false,
            restart_seq: 0,
            pending_restart_seq: None,
            last_restart_result: None,
            boot_attempted: false,
            last_exit: None,
            log_pipe: None,
            log_file: RotatingLog::with_limit(log_path, log_limit),
        }
    }

    fn uptime_secs(&self, now: Duration) -> u64 {
        if self.state != ServiceState::Running {
            return 0;
        }
        self.started_at
            .map_or(0, |started| now.saturating_sub(started).as_secs())
    }

    fn drain_pipe(&mut self) {
        let Some(pipe) = self.log_pipe.as_mut() else {
            return;
        };
        let mut buf = [0u8; 4096];
        let mut eof = false;
        for _ in 0..32 {
            match pipe.read(&mut buf) {
                Ok(0) => {
                    eof = true;
                    break;
                }
                Ok(n) => {
                    let _ = self.log_file.append(&buf[..n]);
                }
                Err(Errno::EAGAIN | Errno::EINTR) => break,
                Err(_) => {
                    eof = true;
                    break;
                }
            }
        }
        if eof {
            self.log_pipe = None;
        }
    }
}

/// Manages all services configured under `/etc/services/*.conf`.
pub struct Supervisor {
    services: BTreeMap<String, ServiceEntry>,
    base_env: BTreeMap<String, String>,
    log_limit: u64,
    shutting_down: bool,
    suppressed_ttys: BTreeSet<String>,
    /// Number of non-service orphan processes reaped by init.
    pub orphans_reaped: u64,
}

impl Supervisor {
    /// Creates an empty supervisor with default environment and 256 KiB log rotation cap.
    pub fn new(settings: &SystemSettings) -> Self {
        Self::with_log_limit(settings, MAX_LOG_BYTES)
    }

    /// Creates an empty supervisor with a custom per-service log rotation byte cap.
    pub fn with_log_limit(settings: &SystemSettings, log_limit: u64) -> Self {
        let mut base_env = BTreeMap::new();
        base_env.insert(String::from("PATH"), String::from("/bin:/usr/bin"));
        base_env.insert(String::from("TZ"), settings.timezone.clone());
        base_env.insert(String::from("FERRITE_KEYBOARD"), settings.keyboard.clone());
        Self {
            services: BTreeMap::new(),
            base_env,
            log_limit,
            shutting_down: false,
            suppressed_ttys: BTreeSet::new(),
            orphans_reaped: 0,
        }
    }

    /// Loads all `*.conf` service definitions from `/etc/services`.
    pub fn load_services(&mut self, sys: &dyn System, log: &mut InitLog) {
        let dir_path = sys.resolve(SERVICES_DIR);
        let logs_dir = sys.resolve(LOGS_DIR);
        let _ = fs::create_dir_all(&logs_dir);

        let entries = match fs::read_dir(&dir_path) {
            Ok(rd) => rd,
            Err(Errno::ENOENT) => {
                log.warn(
                    sys.now_monotonic(),
                    &format!("Service directory {SERVICES_DIR} does not exist"),
                );
                return;
            }
            Err(e) => {
                log.warn(
                    sys.now_monotonic(),
                    &format!("Could not read {SERVICES_DIR}: {e}"),
                );
                return;
            }
        };

        let mut files: Vec<String> = Vec::new();
        for entry in entries.flatten() {
            let name = entry.file_name();
            if name.ends_with(".conf") {
                files.push(name);
            }
        }
        files.sort();

        for file_name in files {
            let Some(stem) = file_name.strip_suffix(".conf") else {
                continue;
            };
            let rel_conf = format!("{SERVICES_DIR}/{file_name}");
            let full_conf = sys.resolve(&rel_conf);
            let text = match fs::read_to_string(&full_conf) {
                Ok(s) => s,
                Err(e) => {
                    log.warn(
                        sys.now_monotonic(),
                        &format!("Could not read {rel_conf}: {e}"),
                    );
                    continue;
                }
            };
            match ServiceConfig::parse(stem, &text) {
                Ok(config) => {
                    let log_path = sys.resolve(&format!("{LOGS_DIR}/{stem}.log"));
                    let entry = ServiceEntry::new(config, rel_conf, log_path, self.log_limit);
                    self.services.insert(String::from(stem), entry);
                }
                Err(reason) => {
                    log.warn(
                        sys.now_monotonic(),
                        &format!("Skipping invalid service file {rel_conf}: {reason}"),
                    );
                }
            }
        }

        self.break_dependency_cycles(sys, log);
        log.info(
            sys.now_monotonic(),
            &format!("Loaded {} service definitions", self.services.len()),
        );
    }

    /// Detects cycles in `after` edges and drops back-edges so boot never deadlocks.
    fn break_dependency_cycles(&mut self, sys: &dyn System, log: &mut InitLog) {
        let names: Vec<String> = self.services.keys().cloned().collect();
        let mut state: BTreeMap<String, u8> = BTreeMap::new(); // 0=unvisited, 1=visiting, 2=done
        let mut drops: Vec<(String, String)> = Vec::new();

        fn dfs(
            node: &str,
            services: &BTreeMap<String, ServiceEntry>,
            state: &mut BTreeMap<String, u8>,
            drops: &mut Vec<(String, String)>,
        ) {
            state.insert(String::from(node), 1);
            let deps = services
                .get(node)
                .map(|s| s.config.after.clone())
                .unwrap_or_default();
            for dep in deps {
                if !services.contains_key(&dep) {
                    continue;
                }
                match state.get(&dep).copied().unwrap_or(0) {
                    0 => dfs(&dep, services, state, drops),
                    1 => drops.push((String::from(node), dep)),
                    _ => {}
                }
            }
            state.insert(String::from(node), 2);
        }

        for name in &names {
            if state.get(name).copied().unwrap_or(0) == 0 {
                dfs(name, &self.services, &mut state, &mut drops);
            }
        }

        for (svc, dep) in drops {
            if let Some(entry) = self.services.get_mut(&svc) {
                entry.config.after.retain(|d| d != &dep);
                log.warn(
                    sys.now_monotonic(),
                    &format!("Removed cyclic dependency '{dep}' from service '{svc}'"),
                );
            }
        }
    }

    /// Starts all enabled services in dependency order, launching ready waves in parallel.
    pub fn start_enabled(&mut self, sys: &mut dyn System, log: &mut InitLog) {
        loop {
            let ready = self.ready_boot_wave();
            if ready.is_empty() {
                break;
            }
            for name in ready {
                if let Some(entry) = self.services.get_mut(&name) {
                    entry.boot_attempted = true;
                }
                let _ = self.spawn_service(sys, &name, log, false);
            }
        }
    }

    fn ready_boot_wave(&self) -> Vec<String> {
        let mut ready = Vec::new();
        for (name, entry) in &self.services {
            if !entry.config.enabled || entry.boot_attempted {
                continue;
            }
            if entry
                .config
                .tty
                .as_deref()
                .is_some_and(|t| self.suppressed_ttys.contains(t))
            {
                continue;
            }
            if entry.state != ServiceState::Stopped {
                continue;
            }
            let deps_ready = entry.config.after.iter().all(|dep| {
                match self.services.get(dep) {
                    // Missing or disabled dependency never blocks other services.
                    None => true,
                    Some(d) if !d.config.enabled => true,
                    Some(d) => d.boot_attempted || d.state == ServiceState::Running,
                }
            });
            if deps_ready {
                ready.push(name.clone());
            }
        }
        ready
    }

    /// Returns the current state of `name`, if loaded.
    #[cfg(test)]
    pub fn state(&self, name: &str) -> Option<ServiceState> {
        self.services.get(name).map(|s| s.state)
    }

    /// Returns the active PID of `name`, if running or stopping.
    #[cfg(test)]
    pub fn pid(&self, name: &str) -> Option<u32> {
        self.services.get(name).and_then(|s| s.pid)
    }

    /// Returns true if `name` is currently in the `Stopping` state.
    pub fn is_stopping(&self, name: &str) -> bool {
        self.services
            .get(name)
            .is_some_and(|s| s.state == ServiceState::Stopping)
    }

    /// Returns true when any service has an active child process.
    pub fn has_running_services(&self) -> bool {
        self.services.values().any(|s| s.pid.is_some())
    }

    /// Suppresses all services bound to `tty`, stopping any currently active process on it.
    pub fn suppress_tty(&mut self, tty: &str, sys: &mut dyn System, log: &mut InitLog) {
        self.suppressed_ttys.insert(String::from(tty));
        let affected: Vec<String> = self
            .services
            .iter()
            .filter(|(_, entry)| entry.config.tty.as_deref() == Some(tty))
            .map(|(name, _)| name.clone())
            .collect();
        for name in affected {
            if let Some(entry) = self.services.get_mut(&name) {
                entry.next_restart_at = None;
                if entry.pid.is_none() && entry.state == ServiceState::Backoff {
                    entry.state = if entry.config.enabled {
                        ServiceState::Stopped
                    } else {
                        ServiceState::Disabled
                    };
                }
            }
            if self.services.get(&name).is_some_and(|e| e.pid.is_some()) {
                let _ = self.stop_service(sys, &name, log);
            }
        }
    }

    /// Releases a previously suppressed `tty` and starts any enabled service attached to it.
    pub fn release_tty(&mut self, tty: &str, sys: &mut dyn System, log: &mut InitLog) {
        self.suppressed_ttys.remove(tty);
        if self.shutting_down {
            return;
        }
        let to_start: Vec<String> = self
            .services
            .iter()
            .filter(|(_, entry)| {
                entry.config.tty.as_deref() == Some(tty)
                    && entry.config.enabled
                    && entry.pid.is_none()
                    && matches!(entry.state, ServiceState::Stopped | ServiceState::Backoff)
            })
            .map(|(name, _)| name.clone())
            .collect();
        for name in to_start {
            if let Some(entry) = self.services.get_mut(&name) {
                entry.boot_attempted = true;
                entry.next_restart_at = None;
            }
            let _ = self.spawn_service(sys, &name, log, false);
        }
    }

    /// Returns true if any supervised service still holds an active process on `tty`.
    pub fn is_tty_busy(&self, tty: &str) -> bool {
        self.services
            .values()
            .any(|s| s.config.tty.as_deref() == Some(tty) && s.pid.is_some())
    }

    /// Returns the outcome of an asynchronous restart for generation `seq`, if completed.
    pub fn restart_result(&self, name: &str, seq: u64) -> Option<core::result::Result<(), String>> {
        self.services
            .get(name)
            .and_then(|entry| entry.last_restart_result.as_ref())
            .and_then(|(recorded_seq, res)| (*recorded_seq == seq).then(|| res.clone()))
    }

    /// Formats `list` output lines (`name state pid restarts uptime`).
    pub fn list_lines(&self, now: Duration) -> Vec<String> {
        self.services
            .values()
            .map(|entry| {
                let pid = entry.pid.unwrap_or(0);
                let uptime = entry.uptime_secs(now);
                format!(
                    "{} {} {} {} {}",
                    entry.config.name,
                    entry.state.as_str(),
                    pid,
                    entry.restarts,
                    uptime
                )
            })
            .collect()
    }

    /// Formats detailed multi-line output for `status NAME`.
    pub fn status_lines(
        &self,
        name: &str,
        now: Duration,
    ) -> core::result::Result<Vec<String>, String> {
        let Some(entry) = self.services.get(name) else {
            return Err(format!("no such service '{name}'"));
        };
        let pid_text = entry
            .pid
            .map_or_else(|| String::from("-"), |p| p.to_string());
        let after_text = if entry.config.after.is_empty() {
            String::from("-")
        } else {
            entry.config.after.join(", ")
        };
        let mut exec_parts = Vec::with_capacity(1 + entry.config.args.len());
        exec_parts.push(entry.config.program.as_str());
        for a in &entry.config.args {
            exec_parts.push(a.as_str());
        }
        let mut lines = Vec::new();
        lines.push(format!("name: {}", entry.config.name));
        lines.push(format!("state: {}", entry.state.as_str()));
        lines.push(format!("enabled: {}", entry.config.enabled));
        lines.push(format!("pid: {pid_text}"));
        lines.push(format!("restarts: {}", entry.restarts));
        lines.push(format!("uptime: {}s", entry.uptime_secs(now)));
        lines.push(format!("user: {}", entry.config.user));
        lines.push(format!("restart: {}", entry.config.restart.as_str()));
        lines.push(format!("after: {after_text}"));
        lines.push(format!("exec: {}", shell::join(&exec_parts)));
        if let Some(tty) = &entry.config.tty {
            lines.push(format!("tty: {tty}"));
        } else {
            lines.push(format!("log: {LOGS_DIR}/{}.log", entry.config.name));
        }
        if let Some(last) = &entry.last_exit {
            lines.push(format!("last_exit: {last}"));
        }
        Ok(lines)
    }

    /// Reads the sanitized tail of `/var/log/<name>.log` for `log NAME`.
    pub fn log_lines(
        &self,
        sys: &dyn System,
        name: &str,
    ) -> core::result::Result<Vec<String>, String> {
        if !self.services.contains_key(name) {
            return Err(format!("no such service '{name}'"));
        }
        let path = sys.resolve(&format!("{LOGS_DIR}/{name}.log"));
        log::read_log_tail(&path).map_err(|e| format!("could not read log: {e}"))
    }

    /// Starts a stopped, disabled, backoff, or failed service manually.
    pub fn start_service(
        &mut self,
        sys: &mut dyn System,
        name: &str,
        log: &mut InitLog,
    ) -> core::result::Result<(), String> {
        if self.shutting_down {
            return Err(String::from("system is shutting down"));
        }
        let Some(entry) = self.services.get_mut(name) else {
            return Err(format!("no such service '{name}'"));
        };
        if entry.state == ServiceState::Running {
            return Ok(());
        }
        if entry.state == ServiceState::Stopping {
            return Err(format!("service '{name}' is currently stopping"));
        }
        entry.rapid_crashes = 0;
        entry.next_restart_at = None;
        entry.stop_then_restart = false;
        if let Some(seq) = entry.pending_restart_seq.take() {
            entry.last_restart_result =
                Some((seq, Err(String::from("restart superseded by start"))));
        }
        self.spawn_service(sys, name, log, false)
    }

    /// Initiates a clean stop (`SIGTERM`, escalating to `SIGKILL` after 5 seconds).
    ///
    /// Returns `Ok(true)` if the service is now stopping asynchronously, or `Ok(false)` if already stopped.
    pub fn stop_service(
        &mut self,
        sys: &mut dyn System,
        name: &str,
        log: &mut InitLog,
    ) -> core::result::Result<bool, String> {
        let now = sys.now_monotonic();
        let Some(entry) = self.services.get_mut(name) else {
            return Err(format!("no such service '{name}'"));
        };
        entry.next_restart_at = None;
        entry.stop_then_restart = false;
        let Some(pid) = entry.pid else {
            entry.state = if entry.config.enabled {
                ServiceState::Stopped
            } else {
                ServiceState::Disabled
            };
            return Ok(false);
        };
        if entry.state == ServiceState::Stopping {
            return Ok(true);
        }
        entry.state = ServiceState::Stopping;
        entry.stop_deadline = Some(now + STOP_GRACE_PERIOD);
        entry.kill_deadline = None;
        entry.kill_sent = false;
        match sys.kill(pid, SIGTERM) {
            Ok(()) => {
                log.info(
                    now,
                    &format!("Sent SIGTERM to service '{name}' (pid {pid})"),
                );
                Ok(true)
            }
            Err(Errno::ESRCH) => {
                entry.pid = None;
                entry.started_at = None;
                entry.stop_deadline = None;
                entry.state = if entry.config.enabled {
                    ServiceState::Stopped
                } else {
                    ServiceState::Disabled
                };
                Ok(false)
            }
            Err(e) => Err(format!("failed to signal '{name}': {e}")),
        }
    }

    /// Restarts a service: if running, stops it cleanly and spawns again once it exits.
    ///
    /// Returns `Ok(Some(seq))` when waiting for the running process to stop before restart,
    /// where `seq` identifies the restart attempt for [`Self::restart_result`].
    pub fn restart_service(
        &mut self,
        sys: &mut dyn System,
        name: &str,
        log: &mut InitLog,
    ) -> core::result::Result<Option<u64>, String> {
        if self.shutting_down {
            return Err(String::from("system is shutting down"));
        }
        if !self.services.contains_key(name) {
            return Err(format!("no such service '{name}'"));
        }
        if self.services[name].pid.is_some() {
            if let Some(entry) = self.services.get(name)
                && entry.state == ServiceState::Stopping
                && entry.stop_then_restart
                && let Some(existing_seq) = entry.pending_restart_seq
            {
                return Ok(Some(existing_seq));
            }
            let stopping = self.stop_service(sys, name, log)?;
            if stopping {
                let mut seq = 0;
                if let Some(entry) = self.services.get_mut(name) {
                    entry.restart_seq = entry.restart_seq.saturating_add(1);
                    seq = entry.restart_seq;
                    entry.stop_then_restart = true;
                    entry.pending_restart_seq = Some(seq);
                }
                return Ok(Some(seq));
            }
        }
        self.start_service(sys, name, log)?;
        Ok(None)
    }

    /// Persists `enabled = true` in `/etc/services/<name>.conf`.
    pub fn enable_service(
        &mut self,
        sys: &dyn System,
        name: &str,
        log: &mut InitLog,
    ) -> core::result::Result<(), String> {
        self.set_enabled(sys, name, true, log)
    }

    /// Persists `enabled = false` in `/etc/services/<name>.conf`.
    pub fn disable_service(
        &mut self,
        sys: &dyn System,
        name: &str,
        log: &mut InitLog,
    ) -> core::result::Result<(), String> {
        self.set_enabled(sys, name, false, log)
    }

    fn set_enabled(
        &mut self,
        sys: &dyn System,
        name: &str,
        enabled: bool,
        log: &mut InitLog,
    ) -> core::result::Result<(), String> {
        let Some(entry) = self.services.get_mut(name) else {
            return Err(format!("no such service '{name}'"));
        };
        let conf_full = sys.resolve(&entry.config_path);
        let text = fs::read_to_string(&conf_full)
            .map_err(|e| format!("could not read {}: {e}", entry.config_path))?;
        let mut cfg = Config::parse(&text);
        cfg.set("enabled", if enabled { "true" } else { "false" })
            .map_err(|e| format!("could not update enabled: {}", e.message))?;
        setup::write_atomic(&conf_full, cfg.to_string().as_bytes(), 0o644)
            .map_err(|e| format!("could not save {}: {e}", entry.config_path))?;
        entry.config.enabled = enabled;
        if enabled && entry.state == ServiceState::Disabled {
            entry.state = ServiceState::Stopped;
        } else if !enabled && matches!(entry.state, ServiceState::Stopped | ServiceState::Backoff) {
            entry.next_restart_at = None;
            entry.state = ServiceState::Disabled;
        }
        log.info(
            sys.now_monotonic(),
            &format!(
                "{} service '{name}'",
                if enabled { "Enabled" } else { "Disabled" }
            ),
        );
        Ok(())
    }

    fn spawn_service(
        &mut self,
        sys: &mut dyn System,
        name: &str,
        log: &mut InitLog,
        is_restart: bool,
    ) -> core::result::Result<(), String> {
        let now = sys.now_monotonic();
        let config = match self.services.get(name) {
            Some(entry) => entry.config.clone(),
            None => return Err(format!("no such service '{name}'")),
        };
        if let Some(tty) = config.tty.as_deref()
            && self.suppressed_ttys.contains(tty)
        {
            return Err(format!(
                "terminal '{tty}' is reserved for emergency console"
            ));
        }

        let ResolvedUser {
            uid,
            gid,
            home: user_home,
        } = match resolve_service_user(sys.root(), &config.user) {
            Ok(info) => info,
            Err(reason) => {
                if let Some(entry) = self.services.get_mut(name) {
                    entry.state = ServiceState::Failed;
                    entry.last_exit = Some(reason.clone());
                }
                log.warn(now, &format!("Service '{name}' user error: {reason}"));
                return Err(reason);
            }
        };

        let mut env = self.base_env.clone();
        env.insert(String::from("USER"), config.user.clone());
        if let Some(home) = user_home {
            env.insert(String::from("HOME"), home);
        }
        for (k, v) in &config.environment {
            env.insert(k.clone(), v.clone());
        }

        let is_tty = config.tty.is_some();
        let req = SpawnRequest {
            program: config.program.clone(),
            args: config.args.clone(),
            env,
            uid,
            gid,
            tty: config.tty.clone(),
            new_session: is_tty,
            controlling_tty: false,
            capture_logs: !is_tty,
        };

        match sys.spawn(&req) {
            Ok(child) => {
                if let Some(nice) = config.nice {
                    let _ = sys.set_priority(child.pid, nice);
                }
                if let Some(entry) = self.services.get_mut(name) {
                    entry.pid = Some(child.pid);
                    entry.started_at = Some(now);
                    entry.state = ServiceState::Running;
                    entry.next_restart_at = None;
                    entry.stop_deadline = None;
                    entry.kill_deadline = None;
                    entry.kill_sent = false;
                    entry.stop_then_restart = false;
                    entry.log_pipe = child.log_pipe;
                    if is_restart {
                        entry.restarts = entry.restarts.saturating_add(1);
                    }
                }
                log.info(
                    now,
                    &format!("Started service '{name}' (pid {})", child.pid),
                );
                Ok(())
            }
            Err(e) => {
                let reason = format!("spawn '{}' failed: {e}", config.program);
                if let Some(entry) = self.services.get_mut(name) {
                    entry.pid = None;
                    entry.started_at = None;
                    entry.state = ServiceState::Failed;
                    entry.last_exit = Some(reason.clone());
                }
                log.warn(now, &format!("Service '{name}' failed to start: {reason}"));
                Err(reason)
            }
        }
    }

    /// Appends `PollFd` entries for all active service stdout/stderr log pipes.
    pub fn collect_poll_fds(&self, out: &mut Vec<PollFd>) {
        for entry in self.services.values() {
            if let Some(pipe) = &entry.log_pipe {
                out.push(poll::pollfd(pipe, POLLIN));
            }
        }
    }

    /// Reads available bytes from all open service log pipes into their rotating log files.
    pub fn drain_logs(&mut self) {
        for entry in self.services.values_mut() {
            entry.drain_pipe();
        }
    }

    /// Reaps all exited children (`WNOHANG`), updating services and accounting for orphans.
    pub fn reap_children(&mut self, sys: &mut dyn System, log: &mut InitLog) -> usize {
        let mut reaped = 0;
        loop {
            match sys.wait_any_nohang() {
                Ok(Some((pid, status))) => {
                    reaped += 1;
                    self.handle_child_exit(sys, pid, status, log);
                }
                Ok(None) | Err(Errno::ECHILD) => break,
                Err(Errno::EINTR) => continue,
                Err(e) => {
                    log.warn(sys.now_monotonic(), &format!("wait_any failed: {e}"));
                    break;
                }
            }
        }
        reaped
    }

    fn handle_child_exit(
        &mut self,
        sys: &mut dyn System,
        pid: u32,
        status: WaitStatus,
        log: &mut InitLog,
    ) {
        let now = sys.now_monotonic();
        let owner = self
            .services
            .iter()
            .find_map(|(name, entry)| (entry.pid == Some(pid)).then(|| name.clone()));

        let Some(name) = owner else {
            self.orphans_reaped = self.orphans_reaped.saturating_add(1);
            log.info(
                now,
                &format!("Reaped orphan pid {pid} ({})", format_wait_status(status)),
            );
            return;
        };

        let mut restart_now = false;
        let mut restart_seq = None;
        if let Some(entry) = self.services.get_mut(&name) {
            entry.drain_pipe();
            entry.log_pipe = None;
            entry.pid = None;
            let ran_for = entry
                .started_at
                .take()
                .map_or(Duration::ZERO, |t| now.saturating_sub(t));
            entry.stop_deadline = None;
            entry.kill_deadline = None;
            entry.kill_sent = false;
            entry.last_exit = Some(format_wait_status(status));

            if entry.state == ServiceState::Stopping || self.shutting_down {
                restart_now = entry.stop_then_restart && !self.shutting_down;
                restart_seq = entry.pending_restart_seq.take();
                entry.stop_then_restart = false;
                entry.state = if entry.config.enabled {
                    ServiceState::Stopped
                } else {
                    ServiceState::Disabled
                };
                if !restart_now && let Some(seq) = restart_seq.take() {
                    let reason = if self.shutting_down {
                        String::from("system is shutting down")
                    } else {
                        String::from("restart aborted")
                    };
                    entry.last_restart_result = Some((seq, Err(reason)));
                }
                log.info(
                    now,
                    &format!("Service '{name}' stopped ({})", format_wait_status(status)),
                );
            } else {
                let is_tty = entry.config.tty.is_some();
                let suppressed = entry
                    .config
                    .tty
                    .as_deref()
                    .is_some_and(|t| self.suppressed_ttys.contains(t));
                let clean = matches!(status, WaitStatus::Exited(0));
                let should_restart = !suppressed
                    && match entry.config.restart {
                        RestartPolicy::Always => true,
                        RestartPolicy::OnFailure => !clean,
                        RestartPolicy::Never => false,
                    };
                if !should_restart {
                    entry.state = if clean || suppressed {
                        if entry.config.enabled {
                            ServiceState::Stopped
                        } else {
                            ServiceState::Disabled
                        }
                    } else {
                        ServiceState::Failed
                    };
                    log.info(
                        now,
                        &format!(
                            "Service '{name}' exited ({}), not restarting",
                            format_wait_status(status)
                        ),
                    );
                } else if is_tty {
                    // Terminal login services must never give up after short sessions.
                    if clean {
                        entry.rapid_crashes = 0;
                        entry.state = ServiceState::Backoff;
                        entry.next_restart_at = Some(now + TTY_CLEAN_RESTART_DELAY);
                        log.info(
                            now,
                            &format!(
                                "Service '{name}' exited ({}), restarting tty session",
                                format_wait_status(status)
                            ),
                        );
                    } else {
                        if ran_for >= HEALTHY_UPTIME {
                            entry.rapid_crashes = 0;
                        }
                        let idx = usize::try_from(entry.rapid_crashes)
                            .unwrap_or(BACKOFF_SECS.len() - 1)
                            .min(BACKOFF_SECS.len() - 1);
                        let delay = Duration::from_secs(BACKOFF_SECS[idx]);
                        entry.rapid_crashes = entry.rapid_crashes.saturating_add(1);
                        entry.state = ServiceState::Backoff;
                        entry.next_restart_at = Some(now + delay);
                        log.warn(
                            now,
                            &format!(
                                "Service '{name}' exited ({}), restarting tty service in {}s (attempt {})",
                                format_wait_status(status),
                                delay.as_secs(),
                                entry.rapid_crashes
                            ),
                        );
                    }
                } else {
                    if ran_for >= HEALTHY_UPTIME {
                        entry.rapid_crashes = 0;
                    }
                    if entry.rapid_crashes >= MAX_RAPID_CRASHES {
                        entry.state = ServiceState::Failed;
                        entry.next_restart_at = None;
                        log.warn(
                            now,
                            &format!(
                                "Service '{name}' crashed {} times rapidly, giving up",
                                entry.rapid_crashes
                            ),
                        );
                    } else {
                        let idx = usize::try_from(entry.rapid_crashes)
                            .unwrap_or(BACKOFF_SECS.len() - 1)
                            .min(BACKOFF_SECS.len() - 1);
                        let delay = Duration::from_secs(BACKOFF_SECS[idx]);
                        entry.rapid_crashes = entry.rapid_crashes.saturating_add(1);
                        entry.state = ServiceState::Backoff;
                        entry.next_restart_at = Some(now + delay);
                        log.warn(
                            now,
                            &format!(
                                "Service '{name}' exited ({}), restarting in {}s (attempt {}/{})",
                                format_wait_status(status),
                                delay.as_secs(),
                                entry.rapid_crashes,
                                MAX_RAPID_CRASHES
                            ),
                        );
                    }
                }
            }
        }

        if restart_now {
            if let Some(entry) = self.services.get_mut(&name) {
                entry.rapid_crashes = 0;
            }
            let result = self.spawn_service(sys, &name, log, true);
            if let Some(seq) = restart_seq
                && let Some(entry) = self.services.get_mut(&name)
            {
                entry.last_restart_result = Some((seq, result));
            }
        }
    }

    /// Advances timers: escalates timed-out stops to `SIGKILL`, resets healthy crash counters,
    /// and fires due backoff restarts.
    pub fn tick(&mut self, sys: &mut dyn System, log: &mut InitLog) {
        self.drain_logs();
        self.reap_children(sys, log);

        let now = sys.now_monotonic();
        let mut to_kill: Vec<(String, u32)> = Vec::new();
        let mut to_abandon: Vec<String> = Vec::new();
        let mut to_restart: Vec<String> = Vec::new();

        for (name, entry) in &mut self.services {
            if entry.state == ServiceState::Running
                && let Some(started) = entry.started_at
                && now.saturating_sub(started) >= HEALTHY_UPTIME
            {
                entry.rapid_crashes = 0;
            }

            if entry.state == ServiceState::Stopping {
                if !entry.kill_sent
                    && let Some(deadline) = entry.stop_deadline
                    && now >= deadline
                    && let Some(pid) = entry.pid
                {
                    to_kill.push((name.clone(), pid));
                } else if entry.kill_sent
                    && let Some(kdead) = entry.kill_deadline
                    && now >= kdead
                {
                    to_abandon.push(name.clone());
                }
            }

            if !self.shutting_down
                && entry.state == ServiceState::Backoff
                && !entry
                    .config
                    .tty
                    .as_deref()
                    .is_some_and(|t| self.suppressed_ttys.contains(t))
                && let Some(at) = entry.next_restart_at
                && now >= at
            {
                to_restart.push(name.clone());
            }
        }

        let mut post_kill_restarts: Vec<(String, Option<u64>)> = Vec::new();
        for (name, pid) in to_kill {
            let res = sys.kill(pid, SIGKILL);
            if let Some(entry) = self.services.get_mut(&name) {
                entry.kill_sent = true;
                entry.kill_deadline = Some(now + KILL_REAP_PERIOD);
                if matches!(res, Err(Errno::ESRCH)) {
                    entry.pid = None;
                    entry.started_at = None;
                    entry.state = if entry.config.enabled {
                        ServiceState::Stopped
                    } else {
                        ServiceState::Disabled
                    };
                    if entry.stop_then_restart && !self.shutting_down {
                        entry.stop_then_restart = false;
                        let seq = entry.pending_restart_seq.take();
                        post_kill_restarts.push((name.clone(), seq));
                    } else if let Some(seq) = entry.pending_restart_seq.take() {
                        entry.last_restart_result =
                            Some((seq, Err(String::from("restart aborted"))));
                    }
                }
            }
            log.warn(
                now,
                &format!("Service '{name}' (pid {pid}) did not exit after 5s, sent SIGKILL"),
            );
        }

        for (name, seq) in post_kill_restarts {
            if let Some(entry) = self.services.get_mut(&name) {
                entry.rapid_crashes = 0;
            }
            let result = self.spawn_service(sys, &name, log, true);
            if let Some(seq) = seq
                && let Some(entry) = self.services.get_mut(&name)
            {
                entry.last_restart_result = Some((seq, result));
            }
        }

        for name in to_abandon {
            if let Some(entry) = self.services.get_mut(&name) {
                entry.drain_pipe();
                entry.log_pipe = None;
                entry.pid = None;
                entry.started_at = None;
                entry.stop_deadline = None;
                entry.kill_deadline = None;
                entry.kill_sent = false;
                entry.stop_then_restart = false;
                if let Some(seq) = entry.pending_restart_seq.take() {
                    entry.last_restart_result =
                        Some((seq, Err(String::from("service did not stop cleanly"))));
                }
                entry.state = ServiceState::Stopped;
            }
        }

        for name in to_restart {
            let _ = self.spawn_service(sys, &name, log, true);
        }
    }

    /// Computes how long the event loop may sleep until the next timer deadline.
    pub fn next_wakeup(&self, now: Duration) -> Duration {
        let mut min_wait = Duration::from_millis(500);
        for entry in self.services.values() {
            if let Some(at) = entry.next_restart_at {
                min_wait = min_wait.min(at.saturating_sub(now));
            }
            if entry.state == ServiceState::Stopping {
                let target = if entry.kill_sent {
                    entry.kill_deadline
                } else {
                    entry.stop_deadline
                };
                if let Some(at) = target {
                    min_wait = min_wait.min(at.saturating_sub(now));
                }
                min_wait = min_wait.min(Duration::from_millis(50));
            }
        }
        min_wait
    }

    /// Sends `SIGTERM` to every running service and disables automatic restarts.
    pub fn begin_shutdown(&mut self, sys: &mut dyn System, log: &mut InitLog) {
        self.shutting_down = true;
        let names: Vec<String> = self.services.keys().cloned().collect();
        for name in names {
            let _ = self.stop_service(sys, &name, log);
        }
    }

    /// Advances clean shutdown and returns true once every service process has exited.
    pub fn step_shutdown(&mut self, sys: &mut dyn System, log: &mut InitLog) -> bool {
        self.tick(sys, log);
        !self.has_running_services()
    }
}

struct ResolvedUser {
    uid: Option<u32>,
    gid: Option<u32>,
    home: Option<String>,
}

fn resolve_service_user(root: &str, username: &str) -> core::result::Result<ResolvedUser, String> {
    if username == "root" {
        return Ok(ResolvedUser {
            uid: Some(0),
            gid: Some(0),
            home: Some(String::from("/root")),
        });
    }
    let db = Database::at(root);
    match db.user(username) {
        Ok(Some(user)) => Ok(ResolvedUser {
            uid: Some(user.uid),
            gid: Some(user.gid),
            home: Some(user.home),
        }),
        Ok(None) => Err(format!("unknown user '{username}'")),
        Err(e) => Err(format!("failed looking up user '{username}': {e}")),
    }
}

fn format_wait_status(status: WaitStatus) -> String {
    match status {
        WaitStatus::Exited(code) => format!("exit {code}"),
        WaitStatus::Killed(sig) => format!("signal {sig}"),
        WaitStatus::Stopped(sig) => format!("stopped {sig}"),
        WaitStatus::Continued => String::from("continued"),
    }
}

#[cfg(test)]
pub(crate) mod test_lock {
    use core::sync::atomic::{AtomicBool, Ordering};
    use core::time::Duration;
    use fe_ulib::thread;

    static REAL_PROC_BUSY: AtomicBool = AtomicBool::new(false);

    /// Serializes host tests that spawn and reap real OS child processes via `wait_any`.
    pub struct RealProcGuard;

    impl RealProcGuard {
        pub fn acquire() -> Self {
            while REAL_PROC_BUSY
                .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
                .is_err()
            {
                thread::sleep(Duration::from_millis(5));
            }
            Self
        }
    }

    impl Drop for RealProcGuard {
        fn drop(&mut self) {
            REAL_PROC_BUSY.store(false, Ordering::Release);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sys::mock::{MockProcBehavior, MockSystem};

    fn write_service(sys: &MockSystem, name: &str, body: &str) {
        let dir = sys.resolve(SERVICES_DIR);
        fs::create_dir_all(&dir).unwrap();
        fs::write(&format!("{dir}/{name}.conf"), body).unwrap();
    }

    #[test]
    fn parses_all_bundled_default_service_files() {
        let defaults = [
            (
                "compositor",
                include_str!("../share/services/compositor.conf"),
            ),
            ("greeter", include_str!("../share/services/greeter.conf")),
            ("netd", include_str!("../share/services/netd.conf")),
            ("sshd", include_str!("../share/services/sshd.conf")),
            ("aid", include_str!("../share/services/aid.conf")),
            ("remoted", include_str!("../share/services/remoted.conf")),
            (
                "serial-login",
                include_str!("../share/services/serial-login.conf"),
            ),
        ];
        for (name, text) in defaults {
            let cfg = ServiceConfig::parse(name, text)
                .unwrap_or_else(|e| panic!("bundled {name}.conf failed to parse: {e}"));
            assert!(cfg.enabled, "{name} should be enabled by default");
            assert!(!cfg.program.is_empty());
        }
        let comp = ServiceConfig::parse(
            "compositor",
            include_str!("../share/services/compositor.conf"),
        )
        .unwrap();
        assert_eq!(comp.nice, Some(-5));
        let sshd =
            ServiceConfig::parse("sshd", include_str!("../share/services/sshd.conf")).unwrap();
        assert_eq!(sshd.nice, Some(-5));
        assert_eq!(sshd.after, alloc::vec![String::from("netd")]);
        let login = ServiceConfig::parse(
            "serial-login",
            include_str!("../share/services/serial-login.conf"),
        )
        .unwrap();
        assert_eq!(login.tty.as_deref(), Some("/dev/console"));
        assert_eq!(login.restart, RestartPolicy::Always);
    }

    #[test]
    fn starts_dependencies_in_order_and_continues_without_compositor() {
        let mut sys = MockSystem::new("svc_deps");
        let mut log = InitLog::new(false);
        // Simulate missing compositor binary.
        sys.fail_spawns
            .insert(String::from("/bin/compositor"), Errno::ENOENT);

        write_service(
            &sys,
            "compositor",
            "exec = /bin/compositor\nrestart = always\n",
        );
        write_service(
            &sys,
            "greeter",
            "exec = /bin/desktop greeter\nafter = compositor\n",
        );
        write_service(&sys, "netd", "exec = /bin/netd\nrestart = always\n");
        write_service(&sys, "sshd", "exec = /bin/sshd\nafter = netd\nnice = -5\n");
        write_service(
            &sys,
            "serial-login",
            "exec = /bin/login\ntty = /dev/console\nrestart = always\n",
        );

        let mut sup = Supervisor::new(&SystemSettings::default());
        sup.load_services(&sys, &mut log);
        sup.start_enabled(&mut sys, &mut log);

        assert_eq!(sup.state("compositor"), Some(ServiceState::Failed));
        assert_eq!(sup.state("netd"), Some(ServiceState::Running));
        assert_eq!(sup.state("sshd"), Some(ServiceState::Running));
        assert_eq!(sup.state("serial-login"), Some(ServiceState::Running));
        assert_eq!(sup.state("greeter"), Some(ServiceState::Running));

        // netd must be spawned before sshd.
        let netd_idx = sys
            .spawn_log
            .iter()
            .position(|r| r.program == "/bin/netd")
            .unwrap();
        let sshd_idx = sys
            .spawn_log
            .iter()
            .position(|r| r.program == "/bin/sshd")
            .unwrap();
        assert!(netd_idx < sshd_idx);

        // serial-login uses new_session without log pipe capture.
        let login_req = sys
            .spawn_log
            .iter()
            .find(|r| r.program == "/bin/login")
            .unwrap();
        assert!(login_req.new_session);
        assert!(!login_req.capture_logs);
        assert_eq!(login_req.tty.as_deref(), Some("/dev/console"));
    }

    #[test]
    fn enforces_exponential_backoff_rapid_crash_limit_and_healthy_reset() {
        let mut sys = MockSystem::new("svc_backoff");
        let mut log = InitLog::new(false);
        write_service(&sys, "flaky", "exec = /bin/flaky\nrestart = on-failure\n");
        sys.script_program(
            "/bin/flaky",
            MockProcBehavior {
                exit_after: Some(Duration::from_millis(100)),
                exit_status: WaitStatus::Exited(1),
                ignore_sigterm: false,
            },
        );

        let mut sup = Supervisor::new(&SystemSettings::default());
        sup.load_services(&sys, &mut log);
        sup.start_enabled(&mut sys, &mut log);
        assert_eq!(sup.state("flaky"), Some(ServiceState::Running));

        // Walk through 5 rapid crashes with delays 1, 2, 4, 8, 16s; 6th crash gives up.
        for delay_secs in [1u64, 2, 4, 8, 16] {
            sys.sleep(Duration::from_millis(150));
            sup.tick(&mut sys, &mut log);
            assert_eq!(sup.state("flaky"), Some(ServiceState::Backoff));
            // Not restarted before delay elapses.
            sys.sleep(Duration::from_millis(delay_secs * 1000 - 100));
            sup.tick(&mut sys, &mut log);
            assert_eq!(sup.state("flaky"), Some(ServiceState::Backoff));
            // Restarted once delay expires.
            sys.sleep(Duration::from_millis(200));
            sup.tick(&mut sys, &mut log);
            assert_eq!(sup.state("flaky"), Some(ServiceState::Running));
        }

        // Next rapid crash exceeds MAX_RAPID_CRASHES -> Failed.
        sys.sleep(Duration::from_millis(150));
        sup.tick(&mut sys, &mut log);
        assert_eq!(sup.state("flaky"), Some(ServiceState::Failed));

        // Manual start resets counter; staying alive >= 60s resets rapid crashes.
        sys.scripted.clear();
        sys.script_program(
            "/bin/flaky",
            MockProcBehavior {
                exit_after: Some(Duration::from_secs(65)),
                exit_status: WaitStatus::Exited(1),
                ignore_sigterm: false,
            },
        );
        sup.start_service(&mut sys, "flaky", &mut log).unwrap();
        sys.sleep(Duration::from_secs(66));
        sup.tick(&mut sys, &mut log);
        assert_eq!(sup.state("flaky"), Some(ServiceState::Backoff));
        // Should use initial 1s backoff again because it stayed healthy >= 60s.
        sys.sleep(Duration::from_secs(1));
        sup.tick(&mut sys, &mut log);
        assert_eq!(sup.state("flaky"), Some(ServiceState::Running));
    }

    #[test]
    fn tty_service_never_hits_crash_limit_on_repeated_short_sessions() {
        let mut sys = MockSystem::new("svc_tty_nolimit");
        let mut log = InitLog::new(false);
        write_service(
            &sys,
            "serial-login",
            "exec = /bin/login\ntty = /dev/console\nrestart = always\n",
        );
        sys.script_program(
            "/bin/login",
            MockProcBehavior {
                exit_after: Some(Duration::from_millis(100)),
                exit_status: WaitStatus::Exited(0),
                ignore_sigterm: false,
            },
        );

        let mut sup = Supervisor::new(&SystemSettings::default());
        sup.load_services(&sys, &mut log);
        sup.start_enabled(&mut sys, &mut log);
        assert_eq!(sup.state("serial-login"), Some(ServiceState::Running));

        // 10 consecutive short clean logouts must never mark the tty service failed.
        for cycle in 0..10 {
            sys.sleep(Duration::from_millis(150));
            sup.tick(&mut sys, &mut log);
            assert_ne!(
                sup.state("serial-login"),
                Some(ServiceState::Failed),
                "tty service failed after clean short session {cycle}"
            );
            sys.sleep(Duration::from_secs(1));
            sup.tick(&mut sys, &mut log);
            assert_eq!(
                sup.state("serial-login"),
                Some(ServiceState::Running),
                "tty service did not restart after clean short session {cycle}"
            );
        }

        // 8 consecutive rapid crashes must still back off without ever entering Failed.
        sys.scripted.clear();
        sys.script_program(
            "/bin/login",
            MockProcBehavior {
                exit_after: Some(Duration::from_millis(100)),
                exit_status: WaitStatus::Exited(1),
                ignore_sigterm: false,
            },
        );
        for cycle in 0..8 {
            sys.sleep(Duration::from_millis(150));
            sup.tick(&mut sys, &mut log);
            assert_eq!(
                sup.state("serial-login"),
                Some(ServiceState::Backoff),
                "tty service must back off rather than fail on rapid crash {cycle}"
            );
            sys.sleep(Duration::from_secs(31));
            sup.tick(&mut sys, &mut log);
            assert_eq!(
                sup.state("serial-login"),
                Some(ServiceState::Running),
                "tty service did not recover after backoff on crash {cycle}"
            );
        }
    }

    #[test]
    fn suppress_and_release_tty_coordinates_console_exclusivity() {
        let mut sys = MockSystem::new("svc_tty_suppress");
        let mut log = InitLog::new(false);
        write_service(
            &sys,
            "serial-login",
            "exec = /bin/login\ntty = /dev/console\nrestart = always\n",
        );
        write_service(&sys, "netd", "exec = /bin/netd\nrestart = always\n");

        let mut sup = Supervisor::new(&SystemSettings::default());
        sup.load_services(&sys, &mut log);
        sup.suppress_tty("/dev/console", &mut sys, &mut log);
        sup.start_enabled(&mut sys, &mut log);

        assert_eq!(sup.state("netd"), Some(ServiceState::Running));
        assert_eq!(sup.state("serial-login"), Some(ServiceState::Stopped));
        assert!(!sup.is_tty_busy("/dev/console"));
        assert!(
            sup.start_service(&mut sys, "serial-login", &mut log)
                .is_err()
        );

        sup.release_tty("/dev/console", &mut sys, &mut log);
        assert_eq!(sup.state("serial-login"), Some(ServiceState::Running));
        assert!(sup.is_tty_busy("/dev/console"));
    }

    #[test]
    fn shutdown_sends_sigterm_then_sigkill_after_5s_and_reaps_orphans() {
        let mut sys = MockSystem::new("svc_shutdown");
        let mut log = InitLog::new(false);
        write_service(&sys, "polite", "exec = /bin/polite\n");
        write_service(&sys, "stubborn", "exec = /bin/stubborn\n");
        sys.script_program(
            "/bin/stubborn",
            MockProcBehavior {
                exit_after: None,
                exit_status: WaitStatus::Exited(0),
                ignore_sigterm: true,
            },
        );

        let mut sup = Supervisor::new(&SystemSettings::default());
        sup.load_services(&sys, &mut log);
        sup.start_enabled(&mut sys, &mut log);
        let polite_pid = sup.pid("polite").unwrap();
        let stubborn_pid = sup.pid("stubborn").unwrap();

        // Inject two orphaned zombies and verify reaping.
        sys.inject_orphan(9001, WaitStatus::Exited(0));
        sys.inject_orphan(9002, WaitStatus::Killed(SIGKILL));
        sup.reap_children(&mut sys, &mut log);
        assert_eq!(sup.orphans_reaped, 2);

        sup.begin_shutdown(&mut sys, &mut log);
        assert!(sys.kill_log.contains(&(polite_pid, SIGTERM)));
        assert!(sys.kill_log.contains(&(stubborn_pid, SIGTERM)));

        // Polite exits immediately on SIGTERM, stubborn stays alive until 5s.
        assert!(!sup.step_shutdown(&mut sys, &mut log));
        assert_eq!(sup.state("polite"), Some(ServiceState::Stopped));
        assert_eq!(sup.state("stubborn"), Some(ServiceState::Stopping));

        sys.sleep(Duration::from_secs(4));
        assert!(!sup.step_shutdown(&mut sys, &mut log));
        assert!(!sys.kill_log.contains(&(stubborn_pid, SIGKILL)));

        sys.sleep(Duration::from_secs(1));
        assert!(!sup.step_shutdown(&mut sys, &mut log));
        assert!(sys.kill_log.contains(&(stubborn_pid, SIGKILL)));

        // Next tick reaps the SIGKILL'd stubborn process.
        assert!(sup.step_shutdown(&mut sys, &mut log));
        assert_eq!(sup.state("stubborn"), Some(ServiceState::Stopped));
    }

    #[test]
    fn enable_and_disable_persist_to_service_file() {
        let sys = MockSystem::new("svc_enable");
        let mut log = InitLog::new(false);
        write_service(
            &sys,
            "demo",
            "# Demo service\nexec = /bin/demo\nenabled = false\n",
        );

        let mut sup = Supervisor::new(&SystemSettings::default());
        sup.load_services(&sys, &mut log);
        assert_eq!(sup.state("demo"), Some(ServiceState::Disabled));

        sup.enable_service(&sys, "demo", &mut log).unwrap();
        assert_eq!(sup.state("demo"), Some(ServiceState::Stopped));
        let updated = fs::read_to_string(&sys.resolve("/etc/services/demo.conf")).unwrap();
        assert_eq!(Config::parse(&updated).get_bool("enabled"), Some(true));
        assert!(updated.contains("# Demo service"));

        sup.disable_service(&sys, "demo", &mut log).unwrap();
        assert_eq!(sup.state("demo"), Some(ServiceState::Disabled));
        let disabled = fs::read_to_string(&sys.resolve("/etc/services/demo.conf")).unwrap();
        assert_eq!(Config::parse(&disabled).get_bool("enabled"), Some(false));
    }

    #[test]
    fn supervises_real_short_helper_processes_with_log_rotation_and_stop() {
        let _guard = test_lock::RealProcGuard::acquire();
        let mut sys = MockSystem::new("svc_real_proc").with_real_processes();
        let mut log = InitLog::new(false);

        let cur_uid = fe_ulib::process::getuid();
        let cur_gid = fe_ulib::process::getgid();
        let svc_user = if cur_uid == 0 {
            "root"
        } else {
            fs::create_dir_all(&sys.resolve("/etc")).unwrap();
            let db = Database::at(sys.root());
            db.init().unwrap();
            let mut req = fe_users::NewUser::new("tester");
            req.uid = Some(cur_uid);
            req.create_home = false;
            db.add_user(&req).unwrap();
            if cur_gid != cur_uid {
                let passwd_path = sys.resolve("/etc/passwd");
                let content = fs::read_to_string(&passwd_path).unwrap();
                let fixed = content.replace(
                    &format!("tester:x:{cur_uid}:{cur_uid}:"),
                    &format!("tester:x:{cur_uid}:{cur_gid}:"),
                );
                fs::write(&passwd_path, fixed).unwrap();
            }
            "tester"
        };

        // Helper 1: prints enough output to rotate a small 512-byte test cap and exits cleanly.
        write_service(
            &sys,
            "chatter",
            &format!(
                "exec = /bin/sh -c \"i=0; while [ $i -lt 40 ]; do echo line-$i-0123456789abcdef; i=$((i+1)); done\"\n\
                 user = {svc_user}\n\
                 restart = never\n"
            ),
        );
        // Helper 2: sleeps until SIGTERM.
        write_service(
            &sys,
            "sleeper",
            &format!(
                "exec = /bin/sh -c \"echo sleeper-ready; sleep 30\"\n\
                 user = {svc_user}\n\
                 restart = on-failure\n"
            ),
        );

        let mut sup = Supervisor::with_log_limit(&SystemSettings::default(), 512);
        sup.load_services(&sys, &mut log);
        sup.start_enabled(&mut sys, &mut log);

        // Wait up to 3 seconds for chatter to exit and drain logs.
        for _ in 0..100 {
            sup.tick(&mut sys, &mut log);
            if sup.state("chatter") == Some(ServiceState::Stopped) {
                break;
            }
            sys.sleep(Duration::from_millis(20));
        }
        assert_eq!(sup.state("chatter"), Some(ServiceState::Stopped));
        let log_cur = sys.resolve("/var/log/chatter.log");
        let log_rot = sys.resolve("/var/log/chatter.log.1");
        assert!(fs::exists(&log_cur), "current service log missing");
        assert!(fs::exists(&log_rot), "rotated service log .1 missing");
        let tail = sup.log_lines(&sys, "chatter").unwrap();
        assert!(tail.iter().any(|line| line.contains("line-39")));

        // Verify sleeper is running and stops cleanly on SIGTERM.
        assert_eq!(sup.state("sleeper"), Some(ServiceState::Running));
        assert!(sup.stop_service(&mut sys, "sleeper", &mut log).unwrap());
        for _ in 0..100 {
            sup.tick(&mut sys, &mut log);
            if !sup.is_stopping("sleeper") {
                break;
            }
            sys.sleep(Duration::from_millis(20));
        }
        assert_eq!(sup.state("sleeper"), Some(ServiceState::Stopped));
    }

    #[test]
    fn concurrent_restarts_share_pending_sequence_and_both_observe_result() {
        let mut sys = MockSystem::new("svc_concurrent_restart");
        let mut log = InitLog::new(false);
        fs::create_dir_all(&sys.resolve("/etc/services")).unwrap();
        fs::write(
            &sys.resolve("/etc/services/demo.conf"),
            "exec = /bin/demo\nuser = root\nrestart = on-failure\nenabled = true\n",
        )
        .unwrap();
        sys.script_program(
            "/bin/demo",
            MockProcBehavior {
                exit_after: None,
                exit_status: WaitStatus::Exited(0),
                ignore_sigterm: false,
            },
        );
        let mut sup = Supervisor::new(&SystemSettings::default());
        sup.load_services(&sys, &mut log);
        sup.start_enabled(&mut sys, &mut log);

        let seq1 = sup
            .restart_service(&mut sys, "demo", &mut log)
            .expect("first restart")
            .expect("async stop");
        let seq2 = sup
            .restart_service(&mut sys, "demo", &mut log)
            .expect("second concurrent restart")
            .expect("shared async stop");
        assert_eq!(seq1, seq2, "concurrent restart must reuse pending sequence");

        // Advance time so stop completes and restart spawns cleanly.
        sys.sleep(Duration::from_millis(50));
        sup.tick(&mut sys, &mut log);
        assert!(!sup.is_stopping("demo"));
        assert_eq!(sup.restart_result("demo", seq1), Some(Ok(())));
        assert_eq!(sup.restart_result("demo", seq2), Some(Ok(())));
    }
}
