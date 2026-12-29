//! Master `sshd` listener daemon.
//!
//! Binds the configured IPv4 address and port, enforces global and per-address
//! unauthenticated connection limits (`max_startups`, `max_startups_per_addr`,
//! `max_connections`), spawns one `sshd --session` process per accepted TCP
//! connection, tracks login completion through a status pipe, and reaps
//! children cleanly on `SIGCHLD` and `SIGTERM`/`SIGINT`.

use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::net::{IpAddr, Ipv4Addr};

#[cfg(not(target_os = "none"))]
use fe_ulib::fs;
use fe_ulib::io::{self, PipeReader, Read};
use fe_ulib::net::TcpListener;
use fe_ulib::poll::{self, POLLERR, POLLHUP, POLLIN, PollFd};
use fe_ulib::prelude::*;
use fe_ulib::process::{self, Command, WNOHANG};
use fe_ulib::signal;
use fe_ulib::time::{Duration, Instant};
use fe_ulib::{Errno, path};
use fe_users::Database;

use crate::config::{RuntimeOptions, SshdConfig};
use crate::hostkey;

/// Descriptor number on which a spawned `sshd --session` inherits the client socket.
pub const SESSION_SOCK_FD: i32 = 3;
/// Descriptor number on which `sshd --session` reports authentication completion.
pub const SESSION_AUTH_FD: i32 = 4;
/// Maximum incoming connections accepted per event-loop iteration so auth pipes,
/// child reaping and signals always make forward progress.
pub const MAX_ACCEPTS_PER_TICK: usize = 16;
/// Backoff duration applied after resource exhaustion (`EMFILE`/`ENFILE`/`ENOMEM`).
const ACCEPT_BACKOFF: Duration = Duration::from_millis(200);
/// Window length for rate-limiting refused-connection log messages.
const REJECT_LOG_WINDOW: Duration = Duration::from_secs(10);
/// Maximum individual refusal lines logged per `REJECT_LOG_WINDOW`.
const REJECT_LOG_BURST: u32 = 5;
/// Maximum byte length of a single auth-completion notification sent over `auth_pipe`.
pub const MAX_AUTH_NOTIFY_BYTES: usize = 512;
const MAX_AUTH_USER_BYTES: usize = 64;
const MAX_AUTH_DETAIL_BYTES: usize = 384;

/// Sanitized login record sent from a post-`setuid` session worker to the
/// privileged master listener over `auth_pipe`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuthNotification {
    /// Authenticated username (empty only for legacy bare `A` markers).
    pub username: String,
    /// Single-line audit log detail (e.g. `Accepted publickey for ...`).
    pub detail: String,
}

fn sanitize_auth_field(input: &str, max_bytes: usize) -> String {
    let mut out = String::with_capacity(input.len().min(max_bytes));
    for ch in input.chars() {
        let clean = if ch == '\0' || ch == '\r' || ch == '\n' || ch == '\t' || ch.is_control() {
            ' '
        } else {
            ch
        };
        if out.len() + clean.len_utf8() > max_bytes {
            break;
        }
        out.push(clean);
    }
    out
}

/// Encode an authenticated login notification for transmission over `auth_pipe`.
///
/// The payload is bounded to [`MAX_AUTH_NOTIFY_BYTES`] (within POSIX `PIPE_BUF`)
/// and contains no embedded NULs, tabs, or newlines inside its fields.
pub fn encode_auth_notification(username: &str, detail: &str) -> Vec<u8> {
    let user = sanitize_auth_field(username, MAX_AUTH_USER_BYTES);
    let msg = sanitize_auth_field(detail, MAX_AUTH_DETAIL_BYTES);
    let mut buf = Vec::with_capacity(4 + user.len() + msg.len());
    buf.extend_from_slice(b"A\t");
    buf.extend_from_slice(user.as_bytes());
    buf.push(b'\t');
    buf.extend_from_slice(msg.as_bytes());
    buf.push(b'\n');
    buf
}

/// Decode a completed auth notification read from `auth_pipe`.
pub fn decode_auth_notification(raw: &[u8]) -> Option<AuthNotification> {
    let no_nl = raw.strip_suffix(b"\n").unwrap_or(raw);
    let trimmed = no_nl.strip_suffix(b"\r").unwrap_or(no_nl);
    if trimmed == b"A" {
        return Some(AuthNotification {
            username: String::new(),
            detail: String::new(),
        });
    }
    let rest = trimmed.strip_prefix(b"A\t")?;
    let text = core::str::from_utf8(rest).ok()?;
    let (user_raw, detail_raw) = text.split_once('\t')?;
    Some(AuthNotification {
        username: sanitize_auth_field(user_raw, MAX_AUTH_USER_BYTES),
        detail: sanitize_auth_field(detail_raw, MAX_AUTH_DETAIL_BYTES),
    })
}

fn valid_notify_username(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_AUTH_USER_BYTES
        && name != "root"
        && name != "."
        && name != ".."
        && !name.contains('/')
        && !name.contains('\\')
        && !name.bytes().any(|b| b < 0x20 || b == 0x7f || b == b' ')
}

/// Active connection table enforcing startup and concurrency limits.
#[derive(Debug, Default)]
pub struct ConnectionTracker {
    entries: Vec<TrackedConnection>,
}

/// One active `sshd --session` child tracked by the listener.
#[derive(Debug)]
pub struct TrackedConnection {
    /// Child process id.
    pub pid: u32,
    /// Client IPv4 address.
    pub peer: Ipv4Addr,
    /// True once the child has reported successful authentication.
    pub authenticated: bool,
    /// Read end of the child's auth-completion notification pipe.
    pub auth_pipe: Option<PipeReader>,
    /// Buffered bytes read from `auth_pipe` until a full line or EOF arrives.
    auth_buf: Vec<u8>,
}

/// Reason a new incoming connection was rejected by the listener.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RejectReason {
    /// Total active connections reached `max_connections`.
    MaxConnections,
    /// Total unauthenticated connections reached `max_startups`.
    MaxStartups,
    /// Unauthenticated connections from this IPv4 reached `max_startups_per_addr`.
    MaxStartupsPerAddr,
}

impl ConnectionTracker {
    /// Create an empty tracker.
    pub fn new() -> Self {
        Self::default()
    }

    /// Total tracked sessions.
    pub fn total(&self) -> usize {
        self.entries.len()
    }

    /// Number of tracked sessions that have not yet authenticated.
    pub fn unauthenticated_total(&self) -> usize {
        self.entries.iter().filter(|e| !e.authenticated).count()
    }

    /// Number of unauthenticated sessions from `peer`.
    pub fn unauthenticated_from(&self, peer: Ipv4Addr) -> usize {
        self.entries
            .iter()
            .filter(|e| !e.authenticated && e.peer == peer)
            .count()
    }

    /// Decide whether a new incoming connection from `peer` is permitted.
    pub fn check_admit(&self, peer: Ipv4Addr, cfg: &SshdConfig) -> Result<(), RejectReason> {
        if self.total() >= cfg.max_connections {
            return Err(RejectReason::MaxConnections);
        }
        if self.unauthenticated_total() >= cfg.max_startups {
            return Err(RejectReason::MaxStartups);
        }
        if self.unauthenticated_from(peer) >= cfg.max_startups_per_addr {
            return Err(RejectReason::MaxStartupsPerAddr);
        }
        Ok(())
    }

    /// Record a newly spawned session child.
    pub fn add(&mut self, pid: u32, peer: Ipv4Addr, auth_pipe: PipeReader) {
        self.entries.push(TrackedConnection {
            pid,
            peer,
            authenticated: false,
            auth_pipe: Some(auth_pipe),
            auth_buf: Vec::new(),
        });
    }

    /// Mark child `pid` as authenticated and release its status pipe.
    pub fn mark_authenticated(&mut self, pid: u32) {
        if let Some(entry) = self.entries.iter_mut().find(|e| e.pid == pid) {
            entry.authenticated = true;
            entry.auth_pipe = None;
            entry.auth_buf.clear();
        }
    }

    /// Remove a reaped child by `pid`.
    pub fn remove(&mut self, pid: u32) {
        self.entries.retain(|e| e.pid != pid);
    }

    /// Borrow all active entries.
    pub fn entries(&self) -> &[TrackedConnection] {
        &self.entries
    }

    /// Mutable access to entries.
    pub fn entries_mut(&mut self) -> &mut [TrackedConnection] {
        &mut self.entries
    }
}

/// Returns `true` when the master listener should poll the listening socket for
/// new incoming connections.
///
/// Polling is paused when global connection or unauthenticated startup limits
/// are saturated, or while an `EMFILE`/`ENFILE`/`ENOMEM` backoff window is active.
pub fn should_poll_listener(
    tracker: &ConnectionTracker,
    cfg: &SshdConfig,
    accept_backoff_until: Option<Instant>,
    now: Instant,
) -> bool {
    if tracker.total() >= cfg.max_connections {
        return false;
    }
    if tracker.unauthenticated_total() >= cfg.max_startups {
        return false;
    }
    if accept_backoff_until.is_some_and(|until| now < until) {
        return false;
    }
    true
}

/// Decision returned by [`RejectLogLimiter`] for a refused connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RejectLogDecision {
    /// Suppressed count from the completed previous window, if any.
    pub flush_suppressed: Option<u64>,
    /// Whether the current refusal should be logged individually.
    pub log_now: bool,
}

/// Token-bucket rate limiter for connection-refusal entries in `/var/log/auth.log`.
#[derive(Debug)]
pub struct RejectLogLimiter {
    window_start: Instant,
    window: Duration,
    burst: u32,
    logged: u32,
    suppressed: u64,
}

impl RejectLogLimiter {
    /// Create a limiter with the specified window duration and burst cap.
    pub fn new(now: Instant, window: Duration, burst: u32) -> Self {
        Self {
            window_start: now,
            window,
            burst,
            logged: 0,
            suppressed: 0,
        }
    }

    /// Record one refusal event and decide whether to emit an individual log line
    /// and/or a summary of previously suppressed refusals.
    pub fn record(&mut self, now: Instant) -> RejectLogDecision {
        let flush_suppressed = self.flush_if_due(now);
        if self.logged < self.burst {
            self.logged += 1;
            RejectLogDecision {
                flush_suppressed,
                log_now: true,
            }
        } else {
            self.suppressed = self.suppressed.saturating_add(1);
            RejectLogDecision {
                flush_suppressed,
                log_now: false,
            }
        }
    }

    /// If the current window has elapsed, reset counters and return the number
    /// of suppressed refusals (when non-zero).
    pub fn flush_if_due(&mut self, now: Instant) -> Option<u64> {
        if now.duration_since(self.window_start) >= self.window {
            let count = self.suppressed;
            self.window_start = now;
            self.logged = 0;
            self.suppressed = 0;
            if count > 0 {
                return Some(count);
            }
        }
        None
    }
}

fn is_resource_exhaustion(err: Errno) -> bool {
    matches!(err, Errno::EMFILE | Errno::ENFILE | Errno::ENOMEM)
}

/// Run the master `sshd` listener daemon.
pub fn run_listener(cfg: SshdConfig, opts: RuntimeOptions, self_exe: String) -> i32 {
    let _ = signal::ignore(signal::SIGPIPE);
    let _ = signal::notify(signal::SIGTERM);
    let _ = signal::notify(signal::SIGINT);
    let _ = signal::notify(signal::SIGCHLD);

    let db = Database::at(&opts.root_dir);
    let host_key_path = resolve_root_path(&opts.root_dir, &cfg.host_key);
    let (host_key, created) = match hostkey::load_or_generate(&host_key_path) {
        Ok(pair) => pair,
        Err(err) => {
            eprintln!("sshd: {host_key_path}: {err}");
            let _ = db.log(
                "sshd",
                &format!("Failed to load host key {host_key_path}: {err}"),
            );
            return 1;
        }
    };
    let fingerprint = host_key.public().fingerprint();
    if created {
        let _ = db.log(
            "sshd",
            &format!("Generated Ed25519 host key {host_key_path} ({fingerprint})"),
        );
    }

    let listener = match TcpListener::bind((cfg.listen_address, cfg.port)) {
        Ok(l) => l,
        Err(err) => {
            eprintln!("sshd: {}:{}: {err}", cfg.listen_address, cfg.port);
            return 1;
        }
    };
    let bound = match listener.local_addr() {
        Ok(addr) => addr,
        Err(err) => {
            eprintln!("sshd: local_addr: {err}");
            return 1;
        }
    };
    if let Err(err) = listener.set_nonblocking(true) {
        eprintln!("sshd: set_nonblocking: {err}");
        return 1;
    }

    #[cfg(not(target_os = "none"))]
    if let Some(ref port_file) = opts.port_file
        && let Err(err) = fs::write_atomic(port_file, format!("{}\n", bound.port()))
    {
        eprintln!("sshd: {port_file}: {err}");
        return 1;
    }

    let _ = db.log(
        "sshd",
        &format!("Server listening on {bound} (host key {fingerprint})"),
    );

    let mut tracker = ConnectionTracker::new();
    let mut shutting_down = false;
    let mut accept_backoff_until: Option<Instant> = None;
    let mut reject_log = RejectLogLimiter::new(Instant::now(), REJECT_LOG_WINDOW, REJECT_LOG_BURST);

    loop {
        reap_finished(&mut tracker, &db);

        while let Some(sig) = signal::take() {
            match sig {
                signal::SIGTERM | signal::SIGINT => {
                    shutting_down = true;
                }
                signal::SIGCHLD => {
                    reap_finished(&mut tracker, &db);
                }
                _ => {}
            }
        }
        if shutting_down {
            break;
        }

        let now = Instant::now();
        if let Some(suppressed) = reject_log.flush_if_due(now) {
            let _ = db.log(
                "sshd",
                &format!("Suppressed {suppressed} connection refusal log entries"),
            );
        }
        if accept_backoff_until.is_some_and(|until| now >= until) {
            accept_backoff_until = None;
        }

        let poll_listener = should_poll_listener(&tracker, &cfg, accept_backoff_until, now);
        let mut poll_fds: Vec<PollFd> =
            Vec::with_capacity(usize::from(poll_listener) + tracker.total());
        let mut pipe_pids: Vec<u32> = Vec::new();
        if poll_listener {
            poll_fds.push(poll::pollfd(&listener, POLLIN));
        }
        for entry in tracker.entries() {
            if let Some(ref pipe) = entry.auth_pipe {
                poll_fds.push(poll::pollfd(pipe, POLLIN));
                pipe_pids.push(entry.pid);
            }
        }

        let mut timeout = Duration::from_millis(200);
        if let Some(until) = accept_backoff_until {
            if until <= now {
                timeout = Duration::from_millis(1);
            } else {
                let rem = until.duration_since(now);
                if rem < timeout {
                    timeout = rem.max(Duration::from_millis(1));
                }
            }
        }

        match poll::poll(&mut poll_fds, Some(timeout)) {
            Ok(_) => {}
            Err(Errno::EINTR) => continue,
            Err(_) => break,
        }

        let pipe_start = usize::from(poll_listener);
        // Check auth-notification pipes first so newly authenticated sessions
        // free their startup slot and record privileged audit/lastlog entries
        // before we evaluate new accepts.
        for (pfd, pid) in poll_fds[pipe_start..].iter().zip(pipe_pids.iter()) {
            if pfd.revents & (POLLIN | POLLHUP | POLLERR) == 0 {
                continue;
            }
            poll_entry_auth_pipe(&mut tracker, *pid, &db);
        }

        if poll_listener && poll_fds[0].revents & POLLIN != 0 {
            let mut accepted_this_tick = 0usize;
            while accepted_this_tick < MAX_ACCEPTS_PER_TICK {
                reap_finished(&mut tracker, &db);
                let now = Instant::now();
                if !should_poll_listener(&tracker, &cfg, accept_backoff_until, now) {
                    break;
                }
                match listener.accept() {
                    Ok((stream, peer_addr)) => {
                        accepted_this_tick += 1;
                        let peer_v4 = match peer_addr.ip() {
                            IpAddr::V4(v4) => v4,
                            IpAddr::V6(_) => {
                                drop(stream);
                                continue;
                            }
                        };
                        if let Err(reason) = tracker.check_admit(peer_v4, &cfg) {
                            let msg = match reason {
                                RejectReason::MaxConnections => "max_connections reached",
                                RejectReason::MaxStartups => "max_startups reached",
                                RejectReason::MaxStartupsPerAddr => "max_startups_per_addr reached",
                            };
                            let decision = reject_log.record(Instant::now());
                            if let Some(suppressed) = decision.flush_suppressed {
                                let _ = db.log(
                                    "sshd",
                                    &format!(
                                        "Suppressed {suppressed} connection refusal log entries"
                                    ),
                                );
                            }
                            if decision.log_now {
                                let _ = db.log(
                                    "sshd",
                                    &format!("Refused connection from {peer_addr}: {msg}"),
                                );
                            }
                            drop(stream);
                            continue;
                        }

                        let (auth_read, auth_write) = match io::pipe() {
                            Ok(pair) => pair,
                            Err(err) => {
                                drop(stream);
                                if is_resource_exhaustion(err) {
                                    accept_backoff_until = Some(Instant::now() + ACCEPT_BACKOFF);
                                    break;
                                }
                                continue;
                            }
                        };
                        let _ = poll::set_nonblocking(&auth_read, true);

                        let mut cmd = Command::new(&self_exe);
                        cmd.env_clear();
                        cmd.arg("--session")
                            .arg("--fd")
                            .arg(SESSION_SOCK_FD.to_string())
                            .arg("--auth-fd")
                            .arg(SESSION_AUTH_FD.to_string())
                            .arg("--host-key")
                            .arg(&host_key_path);
                        #[cfg(not(target_os = "none"))]
                        if opts.root_dir != "/" && !opts.root_dir.is_empty() {
                            cmd.arg("--root").arg(&opts.root_dir);
                        }
                        if opts.config_explicit {
                            cmd.arg("--config").arg(&opts.config_path);
                        }
                        if let Some(ref sftp) = opts.sftp_server_override {
                            cmd.arg("--sftp-server").arg(sftp);
                        }
                        #[cfg(not(target_os = "none"))]
                        if opts.no_switch_user {
                            cmd.arg("--no-switch-user");
                        }
                        #[cfg(not(target_os = "none"))]
                        if opts.no_auth_delay {
                            cmd.arg("--no-auth-delay");
                        }
                        cmd.fd(SESSION_SOCK_FD, &stream)
                            .fd(SESSION_AUTH_FD, &auth_write);

                        match cmd.spawn() {
                            Ok(child) => {
                                tracker.add(child.id(), peer_v4, auth_read);
                            }
                            Err(err) => {
                                let _ = db.log(
                                    "sshd",
                                    &format!("Failed to spawn session for {peer_addr}: {err}"),
                                );
                                if is_resource_exhaustion(err) {
                                    accept_backoff_until = Some(Instant::now() + ACCEPT_BACKOFF);
                                    drop(stream);
                                    drop(auth_write);
                                    break;
                                }
                            }
                        }
                        // Parent closes its copies of the accepted socket and write pipe.
                        drop(stream);
                        drop(auth_write);
                    }
                    Err(Errno::EAGAIN | Errno::EINTR) => break,
                    Err(err) if is_resource_exhaustion(err) => {
                        accept_backoff_until = Some(Instant::now() + ACCEPT_BACKOFF);
                        break;
                    }
                    Err(_) => break,
                }
            }
        }
    }

    // Clean shutdown: terminate all session children and wait briefly before SIGKILL.
    drop(listener);
    for entry in tracker.entries() {
        let _ = process::kill(entry.pid as i32, signal::SIGTERM);
    }
    let deadline = Instant::now() + Duration::from_secs(2);
    while tracker.total() > 0 && Instant::now() < deadline {
        reap_finished(&mut tracker, &db);
        if tracker.total() == 0 {
            break;
        }
        fe_ulib::thread::sleep(Duration::from_millis(20));
    }
    for entry in tracker.entries() {
        let _ = process::kill(entry.pid as i32, signal::SIGKILL);
    }
    while tracker.total() > 0 {
        match process::wait_any(0) {
            Ok(Some((pid, _))) => tracker.remove(pid),
            Ok(None) | Err(Errno::ECHILD) => break,
            Err(Errno::EINTR) => {}
            Err(_) => break,
        }
    }
    let _ = db.log("sshd", "Server stopped");
    0
}

/// Resolve a path against `root_dir` when `root_dir` is not `/`, unless `p`
/// already sits inside `root_dir` or was overridden to an external test path.
pub fn resolve_root_path(root_dir: &str, p: &str) -> String {
    if root_dir == "/" || root_dir.is_empty() {
        return p.to_string();
    }
    if p == crate::config::DEFAULT_HOST_KEY_PATH {
        let trimmed = p.trim_start_matches('/');
        return path::join(root_dir, trimmed);
    }
    p.to_string()
}

fn record_privileged_auth(db: &Database, peer: Ipv4Addr, note: &AuthNotification) {
    if !note.detail.is_empty() {
        let _ = db.log("sshd", &note.detail);
    }
    if valid_notify_username(&note.username) && db.user(&note.username).ok().flatten().is_some() {
        let _ = db.record_login(&note.username, &peer.to_string());
    }
}

fn poll_entry_auth_pipe(tracker: &mut ConnectionTracker, pid: u32, db: &Database) {
    let mut completed: Option<(Ipv4Addr, AuthNotification)> = None;
    let mut drop_pipe = false;

    if let Some(entry) = tracker.entries_mut().iter_mut().find(|e| e.pid == pid)
        && let Some(ref mut pipe) = entry.auth_pipe
    {
        let mut chunk = [0u8; 256];
        loop {
            let remaining = MAX_AUTH_NOTIFY_BYTES.saturating_sub(entry.auth_buf.len());
            if remaining == 0 {
                drop_pipe = true;
                break;
            }
            let cap = remaining.min(chunk.len());
            match pipe.read(&mut chunk[..cap]) {
                Ok(0) => {
                    drop_pipe = true;
                    break;
                }
                Ok(n) => {
                    entry.auth_buf.extend_from_slice(&chunk[..n]);
                    if entry.auth_buf.contains(&b'\n') {
                        drop_pipe = true;
                        break;
                    }
                }
                Err(Errno::EAGAIN | Errno::EINTR) => break,
                Err(_) => {
                    drop_pipe = true;
                    break;
                }
            }
        }
        if drop_pipe {
            let line = match entry.auth_buf.iter().position(|&b| b == b'\n') {
                Some(pos) => &entry.auth_buf[..=pos],
                None => &entry.auth_buf[..],
            };
            if let Some(note) = decode_auth_notification(line) {
                completed = Some((entry.peer, note));
            }
        }
    }

    if let Some((peer, note)) = completed {
        tracker.mark_authenticated(pid);
        record_privileged_auth(db, peer, &note);
    } else if drop_pipe && let Some(entry) = tracker.entries_mut().iter_mut().find(|e| e.pid == pid)
    {
        entry.auth_pipe = None;
        entry.auth_buf.clear();
    }
}

fn reap_finished(tracker: &mut ConnectionTracker, db: &Database) {
    while let Ok(Some((pid, _))) = process::wait_any(WNOHANG) {
        // Drain any final auth notification written just before a short-lived
        // session exited so Accepted logs and lastlog records are never lost.
        poll_entry_auth_pipe(tracker, pid, db);
        tracker.remove(pid);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fe_ulib::io::Write;

    #[test]
    fn tracker_enforces_startup_and_per_address_limits() {
        let cfg = SshdConfig {
            max_startups: 4,
            max_startups_per_addr: 2,
            max_connections: 5,
            ..Default::default()
        };

        let mut tracker = ConnectionTracker::new();
        let a = Ipv4Addr::new(10, 0, 0, 1);
        let b = Ipv4Addr::new(10, 0, 0, 2);
        let c = Ipv4Addr::new(10, 0, 0, 3);

        let mk_pipe = || io::pipe().unwrap().0;
        assert_eq!(tracker.check_admit(a, &cfg), Ok(()));
        tracker.add(101, a, mk_pipe());
        tracker.add(102, a, mk_pipe());
        assert_eq!(
            tracker.check_admit(a, &cfg),
            Err(RejectReason::MaxStartupsPerAddr)
        );

        // Another IP is still allowed until global max_startups is reached.
        assert_eq!(tracker.check_admit(b, &cfg), Ok(()));
        tracker.add(103, b, mk_pipe());
        tracker.add(104, b, mk_pipe());
        assert_eq!(tracker.check_admit(c, &cfg), Err(RejectReason::MaxStartups));

        // Authenticating pid 101 frees an unauthenticated slot for both global and IP a.
        tracker.mark_authenticated(101);
        assert_eq!(tracker.unauthenticated_total(), 3);
        assert_eq!(tracker.unauthenticated_from(a), 1);
        assert_eq!(tracker.check_admit(a, &cfg), Ok(()));

        // Adding a 5th total connection reaches max_connections.
        tracker.add(105, c, mk_pipe());
        assert_eq!(
            tracker.check_admit(c, &cfg),
            Err(RejectReason::MaxConnections)
        );

        tracker.remove(105);
        assert_eq!(tracker.total(), 4);
    }

    #[test]
    fn listener_pauses_polling_at_limits_and_during_backoff() {
        let cfg = SshdConfig {
            max_startups: 2,
            max_startups_per_addr: 2,
            max_connections: 3,
            ..Default::default()
        };
        let mut tracker = ConnectionTracker::new();
        let a = Ipv4Addr::new(10, 0, 0, 1);
        let mk_pipe = || io::pipe().unwrap().0;
        let now = Instant::now();

        assert!(should_poll_listener(&tracker, &cfg, None, now));
        // Active EMFILE backoff pauses polling until it expires.
        assert!(!should_poll_listener(
            &tracker,
            &cfg,
            Some(now + Duration::from_millis(150)),
            now
        ));
        assert!(should_poll_listener(&tracker, &cfg, Some(now), now));

        // Reaching max_startups pauses polling.
        tracker.add(1, a, mk_pipe());
        tracker.add(2, a, mk_pipe());
        assert!(!should_poll_listener(&tracker, &cfg, None, now));

        // Authenticating frees a startup slot -> polling resumes.
        tracker.mark_authenticated(1);
        assert!(should_poll_listener(&tracker, &cfg, None, now));

        // Reaching max_connections pauses polling even if unauthenticated < max_startups.
        tracker.add(3, a, mk_pipe());
        tracker.mark_authenticated(2);
        assert_eq!(tracker.total(), 3);
        assert_eq!(tracker.unauthenticated_total(), 1);
        assert!(!should_poll_listener(&tracker, &cfg, None, now));
    }

    #[test]
    fn reject_log_limiter_rate_limits_and_summarizes() {
        let t0 = Instant::now();
        let mut limiter = RejectLogLimiter::new(t0, Duration::from_secs(10), 3);

        for i in 0..3 {
            let d = limiter.record(t0);
            assert!(d.log_now, "burst item {i} should log");
            assert_eq!(d.flush_suppressed, None);
        }
        for _ in 0..12 {
            let d = limiter.record(t0);
            assert!(!d.log_now, "excess items in window must be suppressed");
            assert_eq!(d.flush_suppressed, None);
        }

        // After the window expires, the next record flushes 12 suppressed entries and logs again.
        let t1 = t0 + Duration::from_secs(11);
        let d = limiter.record(t1);
        assert_eq!(d.flush_suppressed, Some(12));
        assert!(d.log_now);
        assert_eq!(limiter.flush_if_due(t1 + Duration::from_secs(11)), None);
    }

    #[test]
    fn auth_notification_sanitizes_and_records_privileged_log_and_lastlog() {
        let encoded = encode_auth_notification(
            "alice",
            "Accepted publickey for alice\ninjected\0line\tfrom 127.0.0.1",
        );
        assert!(encoded.len() <= MAX_AUTH_NOTIFY_BYTES);
        assert!(!encoded[..encoded.len() - 1].contains(&b'\n'));
        assert!(!encoded.contains(&0));

        let decoded = decode_auth_notification(&encoded).expect("valid auth notification");
        assert_eq!(decoded.username, "alice");
        assert!(!decoded.detail.contains('\n'));
        assert!(!decoded.detail.contains('\0'));
        assert!(decoded.detail.starts_with("Accepted publickey for alice"));

        // Verify poll_entry_auth_pipe marks authenticated, logs Accepted, and writes lastlog.
        let root = format!("/tmp/ferrite-sshd-listener-authpipe-{}", process::id());
        let _ = fe_ulib::fs::remove_dir_all(&root);
        fe_ulib::fs::create_dir_all(&root).unwrap();
        let db = Database::at(&root);
        db.init().unwrap();
        let mut alice = fe_users::NewUser::new("alice");
        alice.create_home = true;
        db.add_user(&alice).unwrap();

        let (reader, mut writer) = io::pipe().unwrap();
        let _ = poll::set_nonblocking(&reader, true);
        let peer = Ipv4Addr::LOCALHOST;
        let mut tracker = ConnectionTracker::new();
        tracker.add(4242, peer, reader);

        let wire = encode_auth_notification(
            "alice",
            "Accepted publickey for alice from 127.0.0.1 port 55555 ssh-ed25519 SHA256:test",
        );
        writer.write_all(&wire).unwrap();
        drop(writer);

        poll_entry_auth_pipe(&mut tracker, 4242, &db);
        assert_eq!(tracker.unauthenticated_total(), 0);
        let auth_log =
            fe_ulib::fs::read_to_string(&path::join(&root, "var/log/auth.log")).unwrap_or_default();
        assert!(
            auth_log.contains("Accepted publickey for alice from 127.0.0.1"),
            "missing Accepted entry in auth.log: {auth_log:?}"
        );
        let last = db.last_login("alice").expect("lastlog entry should exist");
        assert_eq!(last.from, "127.0.0.1");

        let _ = fe_ulib::fs::remove_dir_all(&root);
    }
}
