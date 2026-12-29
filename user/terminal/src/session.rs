//! Terminal backend sessions: real `fe-ulib` PTY with 60 Hz wake throttling, plus mock backend for tests.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use core::time::Duration;

use fe_term::{Config as TermConfig, Event as TermEvent, Terminal};
use fe_ui::Proxy;
use fe_ulib::fs::File;
use fe_ulib::io::{Read, Write};
use fe_ulib::poll::{AsFd, POLLIN, poll, pollfd};
use fe_ulib::process::{Child, Command, ExitStatus, Stdio};
use fe_ulib::sync::Mutex;
use fe_ulib::term::{Pty, WinSize, foreground, set_size};
use fe_ulib::thread::{Builder, JoinHandle};
use fe_ulib::time::Instant;

/// Minimum interval between `Proxy::wake()` calls from a high-throughput PTY reader (60 Hz cap).
pub const MAX_WAKE_INTERVAL: Duration = Duration::from_micros(16_667);

/// Read chunk size used by the PTY reader thread.
const READ_CHUNK_BYTES: usize = 64 * 1024;

/// Configuration for spawning a new PTY session.
#[derive(Clone, Debug)]
pub struct SessionConfig {
    /// Initial rows.
    pub rows: usize,
    /// Initial columns.
    pub cols: usize,
    /// Initial pixel cell dimensions `(width, height)`.
    pub cell_pixels: (u16, u16),
    /// Scrollback line limit.
    pub scrollback_lines: usize,
    /// Allow OSC 52 clipboard writes.
    pub allow_clipboard_write: bool,
    /// Default cursor shape.
    pub cursor_shape: fe_term::CursorShape,
    /// Default cursor blink flag.
    pub cursor_blink: bool,
    /// Explicit command + argv (`-e COMMAND ...`), or `None` for the user's shell.
    pub command: Option<Vec<String>>,
    /// Starting working directory, if specified.
    pub working_directory: Option<String>,
}

/// Shared terminal model protected by a short-held mutex.
pub struct TermShared {
    /// Emulator state machine.
    pub term: Terminal,
    /// Events accumulated since the UI last drained them.
    pub pending_events: Vec<TermEvent>,
    /// True once the PTY master reached EOF or error.
    pub eof: bool,
    /// Human-readable reader error, if any.
    pub read_error: Option<String>,
    /// Total bytes read from the PTY stream (for telemetry and benchmarks).
    pub bytes_read: u64,
    /// Total `Proxy::wake()` notifications issued by the reader thread.
    pub wake_count: u64,
    /// True when new bytes arrived after the last throttled wake and the UI still needs a flush.
    pub dirty_since_wake: bool,
}

impl TermShared {
    fn new(term: Terminal) -> TermShared {
        TermShared {
            term,
            pending_events: Vec::new(),
            eof: false,
            read_error: None,
            bytes_read: 0,
            wake_count: 0,
            dirty_since_wake: false,
        }
    }
}

/// Live PTY-backed shell or command session with an asynchronous reader thread.
pub struct PtySession {
    shared: Arc<Mutex<TermShared>>,
    want_ui: Arc<AtomicBool>,
    stop_flag: Arc<AtomicBool>,
    stop_tx: Option<fe_ulib::io::PipeWriter>,
    master_write: File,
    child: Option<Child>,
    child_pid: i32,
    is_custom_command: bool,
    exit_status: Option<ExitStatus>,
    reader_handle: Option<JoinHandle<()>>,
    command_label: String,
    total_wakes_atomic: Arc<AtomicU64>,
}

impl PtySession {
    /// Spawns a new PTY and child process (either `cfg.command` or the user's shell).
    pub fn spawn(
        cfg: &SessionConfig,
        proxy: Option<Proxy>,
    ) -> core::result::Result<PtySession, String> {
        let pty = Pty::open().map_err(|e| format!("Could not open pseudo terminal ({e:?})."))?;
        let win = WinSize {
            rows: cfg.rows.clamp(1, u16::MAX as usize) as u16,
            cols: cfg.cols.clamp(1, u16::MAX as usize) as u16,
            xpixel: cfg
                .cols
                .saturating_mul(usize::from(cfg.cell_pixels.0))
                .min(u16::MAX as usize) as u16,
            ypixel: cfg
                .rows
                .saturating_mul(usize::from(cfg.cell_pixels.1))
                .min(u16::MAX as usize) as u16,
        };
        let _ = set_size(&pty.master, win);

        let (program, args, label, is_custom) = resolve_command(cfg.command.as_deref());
        let mut cmd = Command::new(&program);
        cmd.args(&args);
        cmd.env("TERM", "xterm-256color");
        cmd.env("COLORTERM", "truecolor");
        if let Some(dir) = &cfg.working_directory
            && !dir.is_empty()
            && fe_ulib::fs::exists(dir)
        {
            cmd.current_dir(dir);
        } else if let Some(home) = fe_ulib::env::home_dir()
            && fe_ulib::fs::exists(&home)
        {
            cmd.current_dir(&home);
        }

        let slave_fd = pty.slave.as_raw_fd();
        cmd.stdin(Stdio::Fd(slave_fd));
        cmd.stdout(Stdio::Fd(slave_fd));
        cmd.stderr(Stdio::Fd(slave_fd));
        cmd.new_session();
        cmd.controlling_terminal(0);
        cmd.foreground(true);

        let child = cmd
            .spawn()
            .map_err(|e| format!("Could not start '{program}' ({e:?})."))?;
        let child_pid = child.id() as i32;

        // Drop the slave handle in the parent so master sees EOF when the child exits.
        let master_read = pty.master;
        drop(pty.slave);

        let master_write = master_read
            .try_clone()
            .map_err(|e| format!("Could not clone terminal master descriptor ({e:?})."))?;
        let reply_write = master_read
            .try_clone()
            .map_err(|e| format!("Could not clone terminal reply descriptor ({e:?})."))?;

        let (stop_rx, stop_tx) =
            fe_ulib::io::pipe().map_err(|e| format!("Could not create wakeup pipe ({e:?})."))?;

        let mut term = Terminal::with_config(TermConfig {
            rows: cfg.rows,
            cols: cfg.cols,
            scrollback_lines: cfg.scrollback_lines,
            scrollback_bytes: 32 * 1024 * 1024,
            allow_clipboard_write: cfg.allow_clipboard_write,
            alternate_scroll: true,
            cursor_shape: cfg.cursor_shape,
            cursor_blink: cfg.cursor_blink,
            ..TermConfig::default()
        });
        term.set_cell_pixels(cfg.cell_pixels.0, cfg.cell_pixels.1);

        let shared = Arc::new(Mutex::new(TermShared::new(term)));
        let want_ui = Arc::new(AtomicBool::new(false));
        let stop_flag = Arc::new(AtomicBool::new(false));
        let total_wakes_atomic = Arc::new(AtomicU64::new(0));

        let shared_bg = Arc::clone(&shared);
        let want_ui_bg = Arc::clone(&want_ui);
        let stop_bg = Arc::clone(&stop_flag);
        let wakes_bg = Arc::clone(&total_wakes_atomic);

        let reader_handle = Builder::new()
            .name(String::from("term-pty-reader"))
            .spawn(move || {
                pty_reader_loop(
                    master_read,
                    reply_write,
                    stop_rx,
                    shared_bg,
                    want_ui_bg,
                    stop_bg,
                    proxy,
                    wakes_bg,
                );
            })
            .map_err(|e| format!("Could not start terminal reader thread ({e:?})."))?;

        Ok(PtySession {
            shared,
            want_ui,
            stop_flag,
            stop_tx: Some(stop_tx),
            master_write,
            child: Some(child),
            child_pid,
            is_custom_command: is_custom,
            exit_status: None,
            reader_handle: Some(reader_handle),
            command_label: label,
            total_wakes_atomic,
        })
    }

    /// Writes bytes directly to the PTY master without locking the terminal model.
    pub fn write_input(&mut self, data: &[u8]) {
        if data.is_empty() {
            return;
        }
        let mut written = 0;
        while written < data.len() {
            match self.master_write.write(&data[written..]) {
                Ok(0) => break,
                Ok(n) => written += n,
                Err(fe_ulib::Errno::EINTR) => continue,
                Err(_) => break,
            }
        }
    }

    /// Updates PTY window dimensions (sending `SIGWINCH` to the foreground process group).
    pub fn resize_pty(&self, rows: usize, cols: usize, cell_w: u16, cell_h: u16) {
        let win = WinSize {
            rows: rows.clamp(1, u16::MAX as usize) as u16,
            cols: cols.clamp(1, u16::MAX as usize) as u16,
            xpixel: cols
                .saturating_mul(usize::from(cell_w))
                .min(u16::MAX as usize) as u16,
            ypixel: rows
                .saturating_mul(usize::from(cell_h))
                .min(u16::MAX as usize) as u16,
        };
        let _ = set_size(&self.master_write, win);
    }

    /// Non-blocking check for whether the child process has exited.
    pub fn poll_exit(&mut self) -> Option<ExitStatus> {
        if let Some(st) = self.exit_status {
            return Some(st);
        }
        if let Some(child) = self.child.as_mut()
            && let Ok(Some(st)) = child.try_wait()
        {
            self.exit_status = Some(st);
            return Some(st);
        }
        None
    }

    /// True if a program is currently running inside this tab that warrants close confirmation.
    ///
    /// For `-e COMMAND` sessions this is true while the command is still alive. For interactive
    /// shell sessions this is true when another foreground process group owns the PTY.
    pub fn has_running_program(&mut self) -> bool {
        if self.poll_exit().is_some() {
            return false;
        }
        if self.is_custom_command {
            return true;
        }
        matches!(foreground(&self.master_write), Ok(pgid) if pgid > 0 && pgid != self.child_pid)
    }

    /// Runs `f` with exclusive access to [`TermShared`], signaling the reader thread to yield promptly.
    pub fn with_shared<R>(&self, f: impl FnOnce(&mut TermShared) -> R) -> R {
        self.want_ui.store(true, Ordering::Release);
        let mut guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        let out = f(&mut guard);
        drop(guard);
        self.want_ui.store(false, Ordering::Release);
        out
    }

    /// Label describing the initial shell or command.
    pub fn command_label(&self) -> &str {
        &self.command_label
    }

    /// Total wake calls emitted by the background reader thread.
    pub fn wake_count(&self) -> u64 {
        self.total_wakes_atomic.load(Ordering::Relaxed)
    }
}

impl Drop for PtySession {
    fn drop(&mut self) {
        self.stop_flag.store(true, Ordering::Release);
        if let Some(mut tx) = self.stop_tx.take() {
            let _ = tx.write(&[1u8]);
        }
        // Best-effort SIGHUP to the child process group on close.
        if self.exit_status.is_none() && self.child_pid > 0 {
            let _ = fe_ulib::process::kill(-self.child_pid, fe_abi::process::SIGHUP);
        }
        if let Some(handle) = self.reader_handle.take() {
            let _ = handle.join();
        }
        if let Some(mut child) = self.child.take()
            && self.exit_status.is_none()
        {
            let _ = child.try_wait();
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn pty_reader_loop(
    mut master_read: File,
    mut reply_write: File,
    stop_rx: fe_ulib::io::PipeReader,
    shared: Arc<Mutex<TermShared>>,
    want_ui: Arc<AtomicBool>,
    stop_flag: Arc<AtomicBool>,
    proxy: Option<Proxy>,
    wakes_atomic: Arc<AtomicU64>,
) {
    let mut buf = alloc::vec![0u8; READ_CHUNK_BYTES];
    let mut last_wake: Option<Instant> = None;

    while !stop_flag.load(Ordering::Acquire) {
        let mut fds = [pollfd(&master_read, POLLIN), pollfd(&stop_rx, POLLIN)];
        // When we deferred a wake due to the 60 Hz cap, wake once the interval elapses even if output stops.
        let timeout = if last_wake.is_some() {
            let needs_flush = shared.lock().map(|g| g.dirty_since_wake).unwrap_or(false);
            if needs_flush {
                let elapsed = last_wake.map(|t| t.elapsed()).unwrap_or(MAX_WAKE_INTERVAL);
                Some(MAX_WAKE_INTERVAL.saturating_sub(elapsed))
            } else {
                None
            }
        } else {
            None
        };

        let ready = match poll(&mut fds, timeout) {
            Ok(n) => n,
            Err(fe_ulib::Errno::EINTR) => continue,
            Err(e) => {
                if let Ok(mut g) = shared.lock() {
                    g.eof = true;
                    g.read_error = Some(format!("Terminal read failed ({e:?})."));
                }
                if let Some(p) = &proxy {
                    p.wake();
                }
                break;
            }
        };

        if stop_flag.load(Ordering::Acquire) || (fds[1].revents & POLLIN != 0) {
            break;
        }

        if ready == 0 {
            // Throttle window expired with un-flushed output; issue one coalesced wake.
            if let Ok(mut g) = shared.lock()
                && g.dirty_since_wake
            {
                g.dirty_since_wake = false;
                g.wake_count += 1;
                drop(g);
                last_wake = Some(Instant::now());
                wakes_atomic.fetch_add(1, Ordering::Relaxed);
                if let Some(p) = &proxy {
                    p.wake();
                }
            }
            continue;
        }

        if fds[0].revents != 0 {
            match master_read.read(&mut buf) {
                Ok(0) => {
                    if let Ok(mut g) = shared.lock() {
                        g.eof = true;
                        g.dirty_since_wake = false;
                        g.wake_count += 1;
                    }
                    wakes_atomic.fetch_add(1, Ordering::Relaxed);
                    if let Some(p) = &proxy {
                        p.wake();
                    }
                    break;
                }
                Ok(n) => {
                    // Yield briefly if the UI thread is waiting for the mutex.
                    if want_ui.load(Ordering::Acquire) {
                        fe_ulib::thread::yield_now();
                    }
                    let replies = {
                        let mut g = shared.lock().unwrap_or_else(|e| e.into_inner());
                        g.term.feed(&buf[..n]);
                        g.bytes_read = g.bytes_read.saturating_add(n as u64);
                        let evs = g.term.take_events();
                        if !evs.is_empty() {
                            g.pending_events.extend(evs);
                        }
                        g.dirty_since_wake = true;
                        g.term.take_replies()
                    };
                    if !replies.is_empty() {
                        let _ = reply_write.write_all(&replies);
                    }
                    let should_wake = match last_wake {
                        None => true,
                        Some(t) => t.elapsed() >= MAX_WAKE_INTERVAL,
                    };
                    if should_wake {
                        if let Ok(mut g) = shared.lock() {
                            g.dirty_since_wake = false;
                            g.wake_count += 1;
                        }
                        last_wake = Some(Instant::now());
                        wakes_atomic.fetch_add(1, Ordering::Relaxed);
                        if let Some(p) = &proxy {
                            p.wake();
                        }
                    }
                }
                Err(fe_ulib::Errno::EINTR) => continue,
                Err(fe_ulib::Errno::EIO) => {
                    // Linux and Ferrite PTYs return EIO when the slave closes.
                    if let Ok(mut g) = shared.lock() {
                        g.eof = true;
                        g.dirty_since_wake = false;
                        g.wake_count += 1;
                    }
                    wakes_atomic.fetch_add(1, Ordering::Relaxed);
                    if let Some(p) = &proxy {
                        p.wake();
                    }
                    break;
                }
                Err(e) => {
                    if let Ok(mut g) = shared.lock() {
                        g.eof = true;
                        g.read_error = Some(format!("Terminal connection closed ({e:?})."));
                        g.dirty_since_wake = false;
                        g.wake_count += 1;
                    }
                    wakes_atomic.fetch_add(1, Ordering::Relaxed);
                    if let Some(p) = &proxy {
                        p.wake();
                    }
                    break;
                }
            }
        }
    }
}

fn resolve_command(explicit: Option<&[String]>) -> (String, Vec<String>, String, bool) {
    if let Some(parts) = explicit
        && let Some((first, rest)) = parts.split_first()
    {
        let label = fe_ulib::path::file_name(first).unwrap_or(first).to_string();
        return (first.clone(), rest.to_vec(), label, true);
    }
    if let Ok(shell) = fe_ulib::env::var("SHELL")
        && !shell.is_empty()
        && fe_ulib::fs::exists(&shell)
    {
        let label = fe_ulib::path::file_name(&shell).unwrap_or("sh").to_string();
        return (shell, Vec::new(), label, false);
    }
    for candidate in ["/bin/sh", "/usr/bin/sh"] {
        if fe_ulib::fs::exists(candidate) {
            return (candidate.to_string(), Vec::new(), String::from("sh"), false);
        }
    }
    (
        String::from("/bin/sh"),
        Vec::new(),
        String::from("sh"),
        false,
    )
}

/// Deterministic in-memory terminal session for headless UI tests and benchmarks.
pub struct MockSession {
    shared: TermShared,
    /// Bytes written by the terminal UI (keys, paste, mouse, replies).
    pub written: Vec<u8>,
    /// Resize history `(rows, cols, cell_w, cell_h)`.
    pub resizes: Vec<(usize, usize, u16, u16)>,
    /// Simulated running foreground program name, if any.
    pub running_program: Option<String>,
    /// Label displayed when no OSC title is set.
    pub label: String,
    /// Optional simulated exit status code.
    pub exited_code: Option<i32>,
}

impl MockSession {
    /// Creates a new mock terminal session.
    pub fn new(cfg: &SessionConfig, label: impl Into<String>) -> MockSession {
        let mut term = Terminal::with_config(TermConfig {
            rows: cfg.rows,
            cols: cfg.cols,
            scrollback_lines: cfg.scrollback_lines,
            scrollback_bytes: 32 * 1024 * 1024,
            allow_clipboard_write: cfg.allow_clipboard_write,
            alternate_scroll: true,
            cursor_shape: cfg.cursor_shape,
            cursor_blink: cfg.cursor_blink,
            ..TermConfig::default()
        });
        term.set_cell_pixels(cfg.cell_pixels.0, cfg.cell_pixels.1);
        MockSession {
            shared: TermShared::new(term),
            written: Vec::new(),
            resizes: Vec::new(),
            running_program: None,
            label: label.into(),
            exited_code: None,
        }
    }

    /// Feeds simulated program output bytes into the mock terminal.
    pub fn feed(&mut self, bytes: &[u8]) {
        self.shared.term.feed(bytes);
        self.shared.bytes_read = self.shared.bytes_read.saturating_add(bytes.len() as u64);
        let evs = self.shared.term.take_events();
        if !evs.is_empty() {
            self.shared.pending_events.extend(evs);
        }
        let replies = self.shared.term.take_replies();
        if !replies.is_empty() {
            self.written.extend_from_slice(&replies);
        }
    }
}

/// Unified session enum backing each terminal tab.
pub enum TabSession {
    /// Live OS pseudo terminal + background reader thread.
    Pty(PtySession),
    /// Deterministic in-memory mock backend for tests.
    Mock(MockSession),
    /// Failed-to-start tab displaying a plain-words error banner while still keeping a terminal model.
    Failed {
        /// Empty terminal buffer so layout and painting stay valid.
        shared: TermShared,
        /// Plain-words explanation of why spawning failed.
        error: String,
        /// Tab label.
        label: String,
    },
}

impl TabSession {
    /// Constructs a failed-to-start tab with a plain-words error message.
    pub fn failed(cfg: &SessionConfig, error: String) -> TabSession {
        let mut term = Terminal::with_config(TermConfig {
            rows: cfg.rows,
            cols: cfg.cols,
            scrollback_lines: cfg.scrollback_lines,
            scrollback_bytes: 32 * 1024 * 1024,
            allow_clipboard_write: cfg.allow_clipboard_write,
            alternate_scroll: true,
            cursor_shape: cfg.cursor_shape,
            cursor_blink: cfg.cursor_blink,
            ..TermConfig::default()
        });
        term.set_cell_pixels(cfg.cell_pixels.0, cfg.cell_pixels.1);
        TabSession::Failed {
            shared: TermShared::new(term),
            error,
            label: String::from("Error"),
        }
    }

    /// Runs `f` with mutable access to the underlying [`TermShared`].
    pub fn with_shared<R>(&mut self, f: impl FnOnce(&mut TermShared) -> R) -> R {
        match self {
            TabSession::Pty(p) => p.with_shared(f),
            TabSession::Mock(m) => f(&mut m.shared),
            TabSession::Failed { shared, .. } => f(shared),
        }
    }

    /// Writes user input bytes to the child process.
    pub fn write_input(&mut self, bytes: &[u8]) {
        match self {
            TabSession::Pty(p) => p.write_input(bytes),
            TabSession::Mock(m) => m.written.extend_from_slice(bytes),
            TabSession::Failed { .. } => {}
        }
    }

    /// Notifies the PTY of a new grid and pixel cell size.
    pub fn resize_pty(&mut self, rows: usize, cols: usize, cell_w: u16, cell_h: u16) {
        match self {
            TabSession::Pty(p) => p.resize_pty(rows, cols, cell_w, cell_h),
            TabSession::Mock(m) => m.resizes.push((rows, cols, cell_w, cell_h)),
            TabSession::Failed { .. } => {}
        }
    }

    /// True if a program is actively running and closing should ask for confirmation.
    pub fn has_running_program(&mut self) -> bool {
        match self {
            TabSession::Pty(p) => p.has_running_program(),
            TabSession::Mock(m) => m.running_program.is_some() && m.exited_code.is_none(),
            TabSession::Failed { .. } => false,
        }
    }

    /// Polls child exit status and returns a short plain-words exit banner if exited.
    pub fn exit_notice(&mut self) -> Option<String> {
        match self {
            TabSession::Pty(p) => {
                let st = p.poll_exit()?;
                if let Some(code) = st.code() {
                    Some(format!("Process exited with code {code}."))
                } else if let Some(sig) = st.signal() {
                    Some(format!("Process ended by signal {sig}."))
                } else {
                    Some(String::from("Process exited."))
                }
            }
            TabSession::Mock(m) => m
                .exited_code
                .map(|c| format!("Process exited with code {c}.")),
            TabSession::Failed { error, .. } => Some(error.clone()),
        }
    }

    /// Default tab label when the program has not set an OSC title.
    pub fn default_label(&self) -> &str {
        match self {
            TabSession::Pty(p) => p.command_label(),
            TabSession::Mock(m) => &m.label,
            TabSession::Failed { label, .. } => label,
        }
    }

    /// Returns a startup/runtime error message if this tab failed.
    pub fn error_message(&self) -> Option<&str> {
        match self {
            TabSession::Failed { error, .. } => Some(error.as_str()),
            _ => None,
        }
    }

    /// Mutable access to mock session in tests.
    pub fn as_mock_mut(&mut self) -> Option<&mut MockSession> {
        match self {
            TabSession::Mock(m) => Some(m),
            _ => None,
        }
    }

    /// Shared reference to mock session in tests.
    pub fn as_mock(&self) -> Option<&MockSession> {
        match self {
            TabSession::Mock(m) => Some(m),
            _ => None,
        }
    }

    /// Shared reference to live PTY session in tests/benchmarks.
    pub fn as_pty(&self) -> Option<&PtySession> {
        match self {
            TabSession::Pty(p) => Some(p),
            _ => None,
        }
    }
}
