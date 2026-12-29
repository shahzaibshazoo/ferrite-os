//! Background worker thread for non-blocking system inspection, storage scans,
//! service log retrieval, custom wallpaper decoding, and privileged `sudo` helper calls.

use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};
use core::time::Duration;
use fe_display::{Appearance, Connection, Request};
use fe_image::{Image, Limits};
use fe_ui::Proxy;
use fe_ulib::fs;
use fe_ulib::io::{Read, Write};
use fe_ulib::poll;
use fe_ulib::process::{Command, Stdio};
use fe_ulib::sync::{Condvar, Mutex};
use fe_ulib::term::Pty;
use fe_ulib::thread::{self, JoinHandle};
use fe_ulib::time::Instant;

use crate::config::{valid_secret_bytes, zero_bytes, zero_vec};
use crate::system::{
    AboutSnapshot, DateTimeSnapshot, NetworkConfigState, RemoteAccessSnapshot, ServiceEntry,
    StorageMount, StorageUsageItem, SystemEnv, UserEntry, load_about, load_datetime, load_network,
    load_remote_access, load_service_log, load_services, load_storage_mounts, load_users,
    scan_storage_breakdown_cancellable,
};

/// Maximum file size (32 MiB) accepted when decoding a custom wallpaper thumbnail.
const MAX_WALLPAPER_BYTES: usize = 32 * 1024 * 1024;
/// Dedicated stack size for the worker thread (enough for image decoding and PTY I/O).
const WORKER_STACK_BYTES: usize = 256 * 1024;
/// Maximum bytes buffered from the privileged helper PTY (64 KiB).
const MAX_HELPER_OUTPUT_BYTES: usize = 64 * 1024;
/// Trusted installed path for the system `sudo` binary on Ferrite OS.
const TRUSTED_SUDO_BIN: &str = "/bin/sudo";
/// Trusted installed path for the system `settings` binary on Ferrite OS.
const TRUSTED_SETTINGS_BIN: &str = "/bin/settings";

/// Work submitted from the UI thread to the background worker.
#[derive(Debug)]
pub enum WorkerTask {
    RefreshAll,
    ScanStorage,
    LoadServiceLog(String),
    LoadWallpaperPreview(String),
    RunPrivileged {
        key: String,
        value: String,
        sudo_password: Vec<u8>,
        secret_stdin: Option<Vec<u8>>,
    },
    BroadcastAppearance(Appearance),
    BroadcastKeyboardLayout(String),
}

impl WorkerTask {
    fn is_mutating(&self) -> bool {
        matches!(
            self,
            WorkerTask::RunPrivileged { .. }
                | WorkerTask::BroadcastAppearance(_)
                | WorkerTask::BroadcastKeyboardLayout(_)
        )
    }

    fn zero_secrets(&mut self) {
        if let WorkerTask::RunPrivileged {
            sudo_password,
            secret_stdin,
            ..
        } = self
        {
            zero_vec(sudo_password);
            if let Some(sec) = secret_stdin.as_mut() {
                zero_vec(sec);
            }
        }
    }

    fn unavailable_outcome(mut self) -> WorkerOutcome {
        self.zero_secrets();
        match &self {
            WorkerTask::RefreshAll => WorkerOutcome::WorkerUnavailable(String::from(
                "Background worker could not start; system refresh unavailable.",
            )),
            WorkerTask::ScanStorage => WorkerOutcome::WorkerUnavailable(String::from(
                "Background worker could not start; storage scan unavailable.",
            )),
            WorkerTask::LoadServiceLog(service) => WorkerOutcome::ServiceLog {
                service: service.clone(),
                result: Err(String::from("Background worker thread is unavailable.")),
            },
            WorkerTask::LoadWallpaperPreview(path) => WorkerOutcome::WallpaperPreview {
                path: path.clone(),
                result: Err(String::from("Background worker thread is unavailable.")),
            },
            WorkerTask::RunPrivileged { key, .. } => WorkerOutcome::PrivilegedDone {
                key: key.clone(),
                result: Err(String::from(
                    "Background worker thread is unavailable; could not run administrator helper.",
                )),
            },
            WorkerTask::BroadcastAppearance(_) => WorkerOutcome::AppearanceSent(Err(String::from(
                "Background worker thread is unavailable.",
            ))),
            WorkerTask::BroadcastKeyboardLayout(_) => WorkerOutcome::KeyboardLayoutSent(Err(
                String::from("Background worker thread is unavailable."),
            )),
        }
    }
}

impl Drop for WorkerTask {
    fn drop(&mut self) {
        self.zero_secrets();
    }
}

/// Complete snapshot produced by `RefreshAll`.
#[derive(Clone, Debug)]
pub struct FullRefresh {
    pub network: NetworkConfigState,
    pub remote: RemoteAccessSnapshot,
    pub users: Result<Vec<UserEntry>, String>,
    pub datetime: DateTimeSnapshot,
    pub mounts: Vec<StorageMount>,
    pub services: Vec<ServiceEntry>,
    pub services_error: Option<String>,
    pub about: AboutSnapshot,
}

/// Result delivered back to the UI thread.
#[derive(Debug)]
pub enum WorkerOutcome {
    Refreshed(Box<FullRefresh>),
    StorageScanned(Vec<StorageUsageItem>),
    ServiceLog {
        service: String,
        result: Result<String, String>,
    },
    WallpaperPreview {
        path: String,
        result: Result<Image, String>,
    },
    PrivilegedDone {
        key: String,
        result: Result<String, String>,
    },
    AppearanceSent(Result<(), String>),
    KeyboardLayoutSent(Result<(), String>),
    WorkerUnavailable(String),
}

struct SharedState {
    tasks: VecDeque<WorkerTask>,
    outcomes: VecDeque<WorkerOutcome>,
    busy: bool,
    shutdown: bool,
}

/// Non-blocking background worker owned by `SettingsApp`.
pub struct SettingsWorker {
    shared: Arc<(Mutex<SharedState>, Condvar)>,
    cancel_scan: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
    proxy: Option<Proxy>,
}

impl SettingsWorker {
    /// Spawns the background worker thread with a bounded stack.
    pub fn spawn(env: SystemEnv, proxy: Option<Proxy>) -> SettingsWorker {
        let shared = Arc::new((
            Mutex::new(SharedState {
                tasks: VecDeque::new(),
                outcomes: VecDeque::new(),
                busy: false,
                shutdown: false,
            }),
            Condvar::new(),
        ));
        let cancel_scan = Arc::new(AtomicBool::new(false));
        let shared_bg = Arc::clone(&shared);
        let cancel_bg = Arc::clone(&cancel_scan);
        let proxy_bg = proxy.clone();
        let handle = thread::Builder::new()
            .name(String::from("settings-worker"))
            .stack_size(WORKER_STACK_BYTES)
            .spawn(move || worker_loop(env, proxy_bg, shared_bg, cancel_bg))
            .ok();
        SettingsWorker {
            shared,
            cancel_scan,
            handle,
            proxy,
        }
    }

    /// Enqueues a background task without blocking, coalescing redundant queued tasks.
    ///
    /// If the worker thread failed to spawn, records an immediate failure outcome
    /// instead of leaving `is_busy()` permanently true.
    pub fn enqueue(&self, task: WorkerTask) {
        let mut g = match self.shared.0.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        if self.handle.is_none() {
            g.outcomes.push_back(task.unavailable_outcome());
            g.busy = false;
            drop(g);
            if let Some(p) = &self.proxy {
                p.wake();
            }
            return;
        }
        match &task {
            WorkerTask::RefreshAll => {
                g.tasks.retain(|t| !matches!(t, WorkerTask::RefreshAll));
            }
            WorkerTask::ScanStorage => {
                if g.tasks.iter().any(|t| matches!(t, WorkerTask::ScanStorage)) {
                    return;
                }
            }
            WorkerTask::BroadcastAppearance(_) => {
                g.tasks
                    .retain(|t| !matches!(t, WorkerTask::BroadcastAppearance(_)));
            }
            WorkerTask::BroadcastKeyboardLayout(_) => {
                g.tasks
                    .retain(|t| !matches!(t, WorkerTask::BroadcastKeyboardLayout(_)));
            }
            _ => {}
        }
        g.tasks.push_back(task);
        g.busy = true;
        self.shared.1.notify_one();
    }

    /// Drains all completed outcomes since the last frame.
    pub fn drain_outcomes(&self) -> Vec<WorkerOutcome> {
        let mut g = match self.shared.0.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        g.outcomes.drain(..).collect()
    }

    /// True while a background task is queued or executing.
    pub fn is_busy(&self) -> bool {
        let g = match self.shared.0.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        g.busy || !g.tasks.is_empty()
    }
}

impl Drop for SettingsWorker {
    fn drop(&mut self) {
        self.cancel_scan.store(true, Ordering::Relaxed);
        {
            let mut g = match self.shared.0.lock() {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
            // Drop read-only pending tasks on exit, but let already-queued
            // privileged mutations and appearance broadcasts finish cleanly.
            g.tasks.retain(|t| t.is_mutating());
            g.shutdown = true;
            self.shared.1.notify_all();
        }
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn worker_loop(
    env: SystemEnv,
    proxy: Option<Proxy>,
    shared: Arc<(Mutex<SharedState>, Condvar)>,
    cancel_scan: Arc<AtomicBool>,
) {
    loop {
        let task = {
            let mut g = match shared.0.lock() {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
            loop {
                if let Some(t) = g.tasks.pop_front() {
                    break t;
                }
                g.busy = false;
                if g.shutdown {
                    return;
                }
                g = match shared.1.wait(g) {
                    Ok(g) => g,
                    Err(p) => p.into_inner(),
                };
            }
        };

        let outcome = match &task {
            WorkerTask::RefreshAll => {
                let network = load_network(&env);
                let (services, services_error) = load_services(&env);
                let remote = load_remote_access(&env, &network, &services);
                let users = load_users(&env);
                let datetime = load_datetime(&env);
                let mounts = load_storage_mounts(&env);
                let about = load_about(&env);
                WorkerOutcome::Refreshed(Box::new(FullRefresh {
                    network,
                    remote,
                    users,
                    datetime,
                    mounts,
                    services,
                    services_error,
                    about,
                }))
            }
            WorkerTask::ScanStorage => WorkerOutcome::StorageScanned(
                scan_storage_breakdown_cancellable(&env, &cancel_scan),
            ),
            WorkerTask::LoadServiceLog(service) => {
                let result = load_service_log(&env, service);
                WorkerOutcome::ServiceLog {
                    service: service.clone(),
                    result,
                }
            }
            WorkerTask::LoadWallpaperPreview(path) => {
                let result = decode_wallpaper_thumb(path);
                WorkerOutcome::WallpaperPreview {
                    path: path.clone(),
                    result,
                }
            }
            WorkerTask::RunPrivileged {
                key,
                value,
                sudo_password,
                secret_stdin,
            } => {
                let result = run_sudo_apply(key, value, sudo_password, secret_stdin.as_deref());
                WorkerOutcome::PrivilegedDone {
                    key: key.clone(),
                    result,
                }
            }
            WorkerTask::BroadcastAppearance(app) => WorkerOutcome::AppearanceSent(
                send_display_request(Request::SetAppearance(app.clone())),
            ),
            WorkerTask::BroadcastKeyboardLayout(name) => WorkerOutcome::KeyboardLayoutSent(
                send_display_request(Request::SetKeyboardLayout { name: name.clone() }),
            ),
        };
        drop(task);

        {
            let mut g = match shared.0.lock() {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
            g.outcomes.push_back(outcome);
            if g.tasks.is_empty() {
                g.busy = false;
            }
        }
        if let Some(p) = &proxy {
            p.wake();
        }
    }
}

/// Connects briefly to the active compositor and sends one privileged shell request.
pub fn send_display_request(req: Request) -> Result<(), String> {
    let mut conn = Connection::connect("org.ferrite.settings")
        .map_err(|e| format!("Display server unavailable ({e})."))?;
    conn.send(&req)
        .map_err(|e| format!("Could not send update to display server ({e})."))
}

/// Reads a regular file up to `limit` bytes without risking OOM on special files.
fn read_regular_file_bounded(path: &str, limit: usize) -> Result<Vec<u8>, String> {
    let meta =
        fs::metadata(path).map_err(|e| format!("Could not inspect wallpaper '{path}': {e}"))?;
    if !meta.is_file() {
        return Err(format!("'{path}' is not a regular image file."));
    }
    if meta.len() > limit as u64 {
        return Err(format!(
            "Wallpaper '{path}' is larger than {} MiB.",
            limit / (1024 * 1024)
        ));
    }
    let mut file =
        fs::File::open(path).map_err(|e| format!("Could not open wallpaper '{path}': {e}"))?;
    let mut out = Vec::with_capacity((meta.len() as usize).min(limit));
    let mut chunk = [0u8; 16384];
    loop {
        let n = file
            .read(&mut chunk)
            .map_err(|e| format!("Could not read wallpaper '{path}': {e}"))?;
        if n == 0 {
            break;
        }
        if out.len().saturating_add(n) > limit {
            return Err(format!(
                "Wallpaper '{path}' exceeds the {} MiB limit.",
                limit / (1024 * 1024)
            ));
        }
        out.extend_from_slice(&chunk[..n]);
    }
    Ok(out)
}

/// Decodes a user-chosen wallpaper picture into a crisp thumbnail (144x84).
pub fn decode_wallpaper_thumb(path: &str) -> Result<Image, String> {
    let raw = read_regular_file_bounded(path, MAX_WALLPAPER_BYTES)?;
    let limits = Limits {
        max_width: 8192,
        max_height: 8192,
        max_pixels: 32 * 1024 * 1024,
        max_frames: 1,
        max_memory: 128 * 1024 * 1024,
    };
    let decoded = fe_image::decode(&raw, &limits)
        .map_err(|e| format!("Could not decode wallpaper image: {e}"))?;
    scale_nearest(&decoded.image, 144, 84)
}

fn scale_nearest(src: &Image, dst_w: u32, dst_h: u32) -> Result<Image, String> {
    let sw = src.width.max(1);
    let sh = src.height.max(1);
    let mut dst = Image::new(dst_w, dst_h)
        .map_err(|e| format!("Could not allocate wallpaper thumbnail: {e}"))?;
    let src_px = &src.pixels;
    let dst_px = &mut dst.pixels;
    for y in 0..dst_h {
        let sy = ((y as u64 * sh as u64) / dst_h as u64).min(sh as u64 - 1) as usize;
        for x in 0..dst_w {
            let sx = ((x as u64 * sw as u64) / dst_w as u64).min(sw as u64 - 1) as usize;
            dst_px[(y * dst_w + x) as usize] = src_px[sy * sw as usize + sx];
        }
    }
    Ok(dst)
}

/// Runs `/bin/sudo -k -- /bin/settings --apply KEY VALUE` inside a PTY so `sudo`
/// reads the password safely without printing it to logs or passing it on the command line.
fn run_sudo_apply(
    key: &str,
    value: &str,
    sudo_password: &[u8],
    secret_stdin: Option<&[u8]>,
) -> Result<String, String> {
    if sudo_password.is_empty() || !valid_secret_bytes(sudo_password) {
        return Err(String::from(
            "Administrator password is empty or contains invalid control bytes.",
        ));
    }
    if let Some(sec) = secret_stdin
        && !valid_secret_bytes(sec)
    {
        return Err(String::from(
            "Password cannot contain line breaks or NUL bytes.",
        ));
    }

    let mut pty = Pty::open()
        .map_err(|e| format!("Could not open terminal for administrator helper ({e})."))?;
    let slave_in = pty
        .slave
        .try_clone()
        .map_err(|e| format!("Could not clone helper terminal stdin ({e})."))?;
    let slave_out = pty
        .slave
        .try_clone()
        .map_err(|e| format!("Could not clone helper terminal stdout ({e})."))?;
    let slave_err = pty.slave;

    let mut cmd = Command::new(TRUSTED_SUDO_BIN);
    cmd.arg("-k")
        .arg("--")
        .arg(TRUSTED_SETTINGS_BIN)
        .arg("--apply")
        .arg(key)
        .arg(value)
        .stdin(Stdio::from(slave_in))
        .stdout(Stdio::from(slave_out))
        .stderr(Stdio::from(slave_err))
        .new_session()
        .controlling_terminal(0);

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("Could not launch sudo helper ({e})."))?;

    let deadline = Instant::now() + Duration::from_secs(20);
    let mut output = Vec::new();
    let mut buf = [0u8; 1024];
    let mut sent_sudo_pw = false;
    let mut sent_secret = secret_stdin.is_none();

    let result = loop {
        if let Ok(Some(status)) = child.try_wait() {
            while output.len() < MAX_HELPER_OUTPUT_BYTES
                && let Ok(true) = poll::wait_readable(&pty.master, Some(Duration::from_millis(20)))
            {
                match pty.master.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        let keep = n.min(MAX_HELPER_OUTPUT_BYTES - output.len());
                        output.extend_from_slice(&buf[..keep]);
                    }
                }
            }
            let text = String::from_utf8_lossy(&output);
            let mut secrets: Vec<&[u8]> = Vec::new();
            if !sudo_password.is_empty() {
                secrets.push(sudo_password);
            }
            if let Some(sec) = secret_stdin
                && !sec.is_empty()
            {
                secrets.push(sec);
            }
            if status.success() {
                break Ok(pick_safe_helper_line(&text, &secrets, "Setting updated."));
            }
            break Err(pick_safe_helper_line(
                &text,
                &secrets,
                "Administrator authentication failed or helper rejected the value.",
            ));
        }

        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            break Err(String::from("Timed out waiting for administrator helper."));
        }

        if let Ok(true) = poll::wait_readable(&pty.master, Some(Duration::from_millis(50)))
            && let Ok(n) = pty.master.read(&mut buf)
            && n > 0
        {
            if output.len() < MAX_HELPER_OUTPUT_BYTES {
                let keep = n.min(MAX_HELPER_OUTPUT_BYTES - output.len());
                output.extend_from_slice(&buf[..keep]);
            }
            let text = String::from_utf8_lossy(&output);
            if let Some(reason) = detect_sudo_rejection(&text, sent_sudo_pw) {
                let _ = child.kill();
                let _ = child.wait();
                break Err(String::from(reason));
            }
            if !sent_sudo_pw && is_sudo_password_prompt(&text) {
                if pty.master.write_all(sudo_password).is_err()
                    || pty.master.write_all(b"\n").is_err()
                {
                    let _ = child.kill();
                    let _ = child.wait();
                    break Err(String::from(
                        "Failed to deliver administrator password to sudo.",
                    ));
                }
                sent_sudo_pw = true;
            } else if !sent_secret
                && text.contains("FERRITE_SECRET_PROMPT")
                && let Some(sec) = secret_stdin
            {
                if pty.master.write_all(sec).is_err() || pty.master.write_all(b"\n").is_err() {
                    let _ = child.kill();
                    let _ = child.wait();
                    break Err(String::from(
                        "Failed to deliver secret input to settings helper.",
                    ));
                }
                sent_secret = true;
            }
        }
    };

    zero_bytes(&mut buf);
    zero_vec(&mut output);
    result
}

/// Checks whether sudo output reports an authorization or authentication rejection.
///
/// Upfront permission denials (`is not in the sudoers`, `not allowed`,
/// `authentication failure`) are checked unconditionally before any password
/// prompt check, while retry/wrong-password phrases require `sent_sudo_pw`.
pub fn detect_sudo_rejection(text: &str, sent_sudo_pw: bool) -> Option<&'static str> {
    let lower = text.to_ascii_lowercase();
    if lower.contains("is not in the sudoers") || lower.contains("not allowed") {
        return Some("Administrator permission was denied by sudo.");
    }
    if lower.contains("authentication failure") {
        return Some("Administrator authentication failed.");
    }
    if sent_sudo_pw && (lower.contains("sorry, try again") || lower.contains("incorrect password"))
    {
        return Some("Administrator password was rejected by sudo.");
    }
    None
}

/// Returns `true` only when the current unterminated trailing PTY line is an
/// actual `sudo` password prompt (not completed helper output containing the
/// word "password").
pub fn is_sudo_password_prompt(text: &str) -> bool {
    if text.contains("FERRITE_SECRET_PROMPT") {
        return false;
    }
    // Completed lines end with '\n'; an interactive sudo prompt waits on the
    // trailing unterminated segment ending in ':'.
    let tail = text.rsplit(['\n', '\r']).next().unwrap_or("").trim();
    if !tail.ends_with(':') {
        return false;
    }
    let lower = tail.to_ascii_lowercase();
    lower == "password:"
        || lower.starts_with("password for ")
        || lower.contains("[sudo] password")
        || lower.contains(" password:")
        || lower.contains(" password for ")
}

/// Selects the last safe, non-empty helper output line while excluding prompt
/// lines and any line containing a known secret.
pub fn pick_safe_helper_line(text: &str, secrets: &[&[u8]], fallback: &str) -> String {
    let secret_strs: Vec<&str> = secrets
        .iter()
        .filter_map(|s| core::str::from_utf8(s).ok())
        .filter(|s| !s.is_empty())
        .collect();

    for line in text.lines().rev() {
        let trimmed = line.trim();
        if trimmed.is_empty()
            || trimmed.contains("FERRITE_SECRET_PROMPT")
            || trimmed.contains("[sudo] password")
            || is_sudo_password_prompt(trimmed)
        {
            continue;
        }
        if secret_strs.iter().any(|sec| trimmed.contains(sec)) {
            continue;
        }
        return String::from(trimmed);
    }
    String::from(fallback)
}
