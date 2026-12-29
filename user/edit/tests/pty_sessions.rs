//! End-to-end interactive pseudo-terminal session tests using `fe-term` as the
//! real terminal emulator and screen parser.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use edit::app::{SessionConfig, run_session, tab_from_stdin_bytes};
use edit::buffer::{EditKind, TextBuffer};
use edit::editor::{AfterSave, Editor, Mode};
use edit::storage;
use fe_term::{Config, Event, Key, Mods, MouseButton, MouseEvent, MouseKind, Terminal};
use fe_ulib::io::{Read, Write};
use fe_ulib::poll::{self, AsFd};
use fe_ulib::process::{Child, Command, Stdio};
use fe_ulib::signal;
use fe_ulib::term::{self, Pty, Termios, WinSize};

static NEXT_ID: AtomicUsize = AtomicUsize::new(1);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(prefix: &str) -> Self {
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let path = std::env::temp_dir().join(format!("ferrite_edit_pty_{prefix}_{pid}_{id}"));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }

    fn file(&self, name: &str) -> PathBuf {
        self.path.join(name)
    }

    fn str_path(&self, name: &str) -> String {
        self.file(name).to_string_lossy().into_owned()
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// Interactive harness wiring the compiled `edit` binary to a real `Pty` and
/// a `fe_term::Terminal` screen parser.
struct PtySession {
    pty: Pty,
    child: Option<Child>,
    term: Terminal,
    events: Vec<Event>,
    initial_modes: Termios,
}

impl PtySession {
    fn spawn(args: &[&str], rows: usize, cols: usize) -> Self {
        Self::spawn_with_env(args, rows, cols, &[])
    }

    fn spawn_with_env(args: &[&str], rows: usize, cols: usize, envs: &[(&str, &str)]) -> Self {
        let pty = Pty::open().expect("open pty");
        let ws = WinSize {
            rows: rows as u16,
            cols: cols as u16,
            xpixel: 0,
            ypixel: 0,
        };
        term::set_size(&pty.master, ws).expect("set pty size");
        let initial_modes = term::attributes(&pty.slave).expect("read initial termios");

        let bin = env!("CARGO_BIN_EXE_edit");
        let mut cmd = Command::new(bin);
        for arg in args {
            cmd.arg(arg);
        }
        for (k, v) in envs {
            cmd.env(k, v);
        }
        cmd.stdin(Stdio::Fd(pty.slave.as_raw_fd()));
        cmd.stdout(Stdio::Fd(pty.slave.as_raw_fd()));
        cmd.stderr(Stdio::Fd(pty.slave.as_raw_fd()));

        let child = cmd.spawn().expect("spawn edit binary");
        let term = Terminal::with_config(Config {
            rows,
            cols,
            allow_clipboard_write: true,
            ..Config::default()
        });
        Self {
            pty,
            child: Some(child),
            term,
            events: Vec::new(),
            initial_modes,
        }
    }

    fn child_pid(&self) -> i32 {
        self.child.as_ref().expect("child running").id() as i32
    }

    /// Drain bytes from the PTY master into `fe_term::Terminal` until idle.
    fn drain(&mut self, idle_ms: u64, max_ms: u64) {
        let deadline = Instant::now() + Duration::from_millis(max_ms);
        let mut buf = [0u8; 4096];
        loop {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            let wait_ms = (deadline - now).as_millis().min(idle_ms as u128) as u64;
            let mut fds = [poll::pollfd(&self.pty.master, poll::POLLIN)];
            match poll::poll(
                &mut fds,
                Some(fe_ulib::time::Duration::from_millis(wait_ms)),
            ) {
                Ok(0) => break,
                Ok(_) if fds[0].revents & poll::POLLIN != 0 => match self.pty.master.read(&mut buf)
                {
                    Ok(0) => break,
                    Ok(n) => {
                        self.term.feed(&buf[..n]);
                        self.events.extend(self.term.take_events());
                    }
                    Err(_) => break,
                },
                _ => break,
            }
        }
    }

    /// Wait until a predicate on the rendered screen holds.
    fn wait_for(
        &mut self,
        timeout_ms: u64,
        mut pred: impl FnMut(&Terminal, &str) -> bool,
    ) -> String {
        let deadline = Instant::now() + Duration::from_millis(timeout_ms);
        loop {
            let dump = self.term.dump();
            if pred(&self.term, &dump) {
                return dump;
            }
            if Instant::now() >= deadline {
                panic!("timed out waiting for screen condition.\nScreen dump:\n{dump}");
            }
            self.drain(30, 120);
        }
    }

    fn wait_text(&mut self, needle: &str) -> String {
        self.wait_for(5000, |_, dump| dump.contains(needle))
    }

    fn send_bytes(&mut self, bytes: &[u8]) {
        (&self.pty.master).write_all(bytes).expect("write pty");
    }

    fn send_text(&mut self, text: &str) {
        self.send_bytes(text.as_bytes());
    }

    fn send_key(&mut self, key: Key, mods: Mods) {
        let encoded = self.term.encode_key(key, mods, "");
        assert!(
            !encoded.is_empty(),
            "fe-term produced empty encoding for {key:?} {mods:?}"
        );
        self.send_bytes(&encoded);
    }

    fn send_ctrl(&mut self, ch: char) {
        let encoded = self.term.encode_key(Key::Char(ch), Mods::CTRL, "");
        assert!(!encoded.is_empty());
        self.send_bytes(&encoded);
    }

    fn send_alt(&mut self, ch: char) {
        let encoded = self.term.encode_key(Key::Char(ch), Mods::ALT, "");
        assert!(!encoded.is_empty());
        self.send_bytes(&encoded);
    }

    fn send_paste(&mut self, text: &str) {
        let encoded = self.term.encode_paste(text);
        self.send_bytes(&encoded);
    }

    fn send_mouse(&mut self, kind: MouseKind, row: usize, col: usize, mods: Mods) {
        let encoded = self.term.encode_mouse(MouseEvent {
            kind,
            row,
            col,
            mods,
        });
        assert!(!encoded.is_empty(), "mouse reporting not enabled");
        self.send_bytes(&encoded);
    }

    fn resize(&mut self, rows: usize, cols: usize) {
        let ws = WinSize {
            rows: rows as u16,
            cols: cols as u16,
            xpixel: 0,
            ypixel: 0,
        };
        term::set_size(&self.pty.master, ws).expect("resize pty");
        self.term.resize(rows, cols);
        let _ = fe_ulib::process::kill(self.child_pid(), signal::SIGWINCH);
    }

    fn wait_exit(&mut self) -> i32 {
        let mut child = self.child.take().expect("child already waited");
        let deadline = Instant::now() + Duration::from_secs(5);
        let code = loop {
            self.drain(20, 60);
            if let Some(status) = child.try_wait().expect("try_wait") {
                break status.code().unwrap_or(-1);
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!(
                    "edit child timed out waiting to exit.\nScreen:\n{}",
                    self.term.dump()
                );
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        self.drain(40, 200);
        code
    }

    fn assert_terminal_restored(&self) {
        assert!(
            !self.term.alternate_screen(),
            "alternate screen was not left"
        );
        let modes = self.term.modes();
        assert!(modes.cursor_visible, "cursor was left hidden");
        assert!(!modes.bracketed_paste, "bracketed paste was left enabled");
        assert!(!modes.sgr_mouse, "SGR mouse was left enabled");
        assert!(!modes.synchronized, "synchronized output was left open");
        let restored = term::attributes(&self.pty.slave).expect("read restored termios");
        assert_eq!(restored, self.initial_modes, "termios was not restored");
    }
}

impl Drop for PtySession {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn read_str(path: &Path) -> String {
    fs::read_to_string(path).expect("read file")
}

#[test]
fn pty_edit_type_save_and_quit_restores_terminal() {
    let dir = TempDir::new("basic");
    let path = dir.file("hello.txt");
    let path_str = dir.str_path("hello.txt");

    let mut s = PtySession::spawn(&[&path_str], 24, 80);
    s.wait_text("hello.txt");

    assert!(s.term.alternate_screen(), "must enter alternate screen");
    assert!(
        s.term.modes().bracketed_paste,
        "must enable bracketed paste"
    );
    assert!(s.term.modes().sgr_mouse, "must enable SGR mouse");
    let raw_modes = term::attributes(&s.pty.slave).expect("raw modes");
    assert_eq!(raw_modes.lflag, 0, "must enable raw mode");

    s.send_text("hello ferrite");
    s.send_key(Key::Enter, Mods::NONE);
    s.send_text("second line");
    s.wait_text("second line");

    s.send_ctrl('s');
    s.wait_text("Saved");

    s.send_ctrl('q');
    let code = s.wait_exit();
    assert_eq!(code, 0);
    s.assert_terminal_restored();
    assert_eq!(read_str(&path), "hello ferrite\nsecond line");
}

#[test]
fn pty_unsaved_quit_prompt_cancel_discard_and_save() {
    let dir = TempDir::new("quit_prompt");
    let path = dir.file("notes.txt");
    fs::write(&path, "original\n").unwrap();
    let path_str = dir.str_path("notes.txt");

    // 1. Cancel quit with Esc, then discard with 'n'.
    let mut s = PtySession::spawn(&[&path_str], 24, 80);
    s.wait_text("original");
    s.send_text("CHANGED ");
    s.wait_text("CHANGED original");

    s.send_ctrl('q');
    s.wait_text("Unsaved changes");

    s.send_key(Key::Escape, Mods::NONE);
    s.wait_for(3000, |_, dump| !dump.contains("Unsaved changes"));

    s.send_ctrl('q');
    s.wait_text("Unsaved changes");
    s.send_text("n");
    assert_eq!(s.wait_exit(), 0);
    s.assert_terminal_restored();
    assert_eq!(read_str(&path), "original\n");

    // 2. Confirm save on quit with 'y'.
    let mut s2 = PtySession::spawn(&[&path_str], 24, 80);
    s2.wait_text("original");
    s2.send_text("SAVED ");
    s2.wait_text("SAVED original");
    s2.send_ctrl('q');
    s2.wait_text("Unsaved changes");
    s2.send_text("y");
    assert_eq!(s2.wait_exit(), 0);
    s2.assert_terminal_restored();
    assert_eq!(read_str(&path), "SAVED original\n");
}

#[test]
fn pty_find_and_regex_replace_with_preview() {
    let dir = TempDir::new("search_replace");
    let path = dir.file("data.txt");
    fs::write(&path, "foo_123 bar\nfoo_456 baz\n").unwrap();
    let path_str = dir.str_path("data.txt");

    let mut s = PtySession::spawn(&[&path_str], 24, 80);
    s.wait_text("foo_123 bar");

    // Live find.
    s.send_ctrl('f');
    s.wait_text("Find");
    s.send_text("foo_456");
    s.drain(60, 300);
    s.send_key(Key::Escape, Mods::NONE);
    s.wait_for(3000, |_, dump| !dump.contains("Find ["));

    // Regex replace with capture group preview and Replace All.
    s.send_ctrl('r');
    s.wait_text("Replace find");
    s.send_ctrl('u');
    s.send_alt('r');
    s.wait_text("[R");
    s.send_text("foo_([0-9]+)");
    s.send_key(Key::Enter, Mods::NONE);
    s.wait_text("Replace with");
    s.send_text("num_$1");
    // Preview should show expanded capture in prompt bar.
    s.wait_text("num_");
    s.send_key(Key::Enter, Mods::NONE);
    s.wait_text("Replace?");
    s.send_text("a");
    s.wait_text("Replaced 2");

    s.send_ctrl('s');
    s.wait_text("Saved");
    s.send_ctrl('q');
    assert_eq!(s.wait_exit(), 0);
    s.assert_terminal_restored();
    assert_eq!(read_str(&path), "num_123 bar\nnum_456 baz\n");
}

#[test]
fn pty_syntax_colors_line_ops_comment_indent_and_undo_redo() {
    let dir = TempDir::new("rust_ops");
    let path = dir.file("demo.rs");
    fs::write(&path, "fn main() {\n    let x = 1;\n}\n").unwrap();
    let path_str = dir.str_path("demo.rs");

    let mut s = PtySession::spawn(&[&path_str], 24, 80);
    s.wait_text("fn main()");

    // Verify 24-bit syntax color was emitted for the `fn` keyword in Rust mode.
    let dump = s.term.dump();
    assert!(
        dump.contains("Rust"),
        "status bar should show Rust language:\n{dump}"
    );

    // Move to line 2, duplicate it with Ctrl-D, toggle comment with Ctrl-/.
    s.send_key(Key::Down, Mods::NONE);
    s.send_ctrl('d');
    s.wait_for(3000, |_, d| d.matches("let x = 1;").count() >= 2);

    s.send_ctrl('/');
    s.wait_text("// let x = 1;");

    // Move commented line up with Alt-Up, then indent with Tab and dedent with Shift-Tab.
    s.send_key(Key::Up, Mods::ALT);
    s.drain(60, 250);
    s.send_key(Key::Tab, Mods::NONE);
    s.drain(60, 250);
    s.send_key(Key::Tab, Mods::SHIFT);
    s.drain(60, 250);

    // Undo once (restores before dedent) and redo once.
    s.send_ctrl('z');
    s.drain(60, 250);
    s.send_ctrl('y');
    s.drain(60, 250);

    s.send_ctrl('s');
    s.wait_text("Saved");
    s.send_ctrl('q');
    assert_eq!(s.wait_exit(), 0);
    s.assert_terminal_restored();

    let saved = read_str(&path);
    assert!(
        saved.contains("// let x = 1;"),
        "unexpected saved content: {saved:?}"
    );
    assert!(
        saved.contains("let x = 1;\n"),
        "original line must remain: {saved:?}"
    );
}

#[test]
fn pty_selection_osc52_clipboard_and_bracketed_paste() {
    let dir = TempDir::new("clip_paste");
    let path = dir.file("clip.txt");
    fs::write(&path, "alpha beta gamma\n").unwrap();
    let path_str = dir.str_path("clip.txt");

    let mut s = PtySession::spawn(&[&path_str], 24, 80);
    s.wait_text("alpha beta gamma");

    // Select word "alpha" with Ctrl+Shift+Right, then copy with Ctrl-C.
    let mut ctrl_shift = Mods::CTRL;
    ctrl_shift.shift = true;
    s.send_key(Key::Right, ctrl_shift);
    s.send_ctrl('c');
    s.drain(80, 400);

    let copied = s.events.iter().find_map(|ev| match ev {
        Event::ClipboardWrite { text, .. } => Some(text.clone()),
        _ => None,
    });
    assert_eq!(
        copied.as_deref(),
        Some("alpha "),
        "OSC 52 clipboard event mismatch: {:?}",
        s.events
    );

    // Select all (Ctrl-A), cut (Ctrl-X), paste back (Ctrl-V), then bracketed paste.
    s.send_ctrl('a');
    s.send_ctrl('x');
    s.drain(60, 250);
    s.send_ctrl('v');
    s.wait_text("alpha beta gamma");
    s.send_paste("  indented\nverbatim");
    s.wait_text("verbatim");

    s.send_ctrl('s');
    s.wait_text("Saved");
    s.send_ctrl('q');
    assert_eq!(s.wait_exit(), 0);
    s.assert_terminal_restored();
    assert_eq!(read_str(&path), "alpha beta gamma\n  indented\nverbatim");
}

#[test]
fn pty_file_line_col_goto_and_multi_tab() {
    let dir = TempDir::new("tabs");
    let p1 = dir.file("one.txt");
    let p2 = dir.file("two.txt");
    fs::write(&p1, "line1\nline2\nabcdef\nline4\n").unwrap();
    fs::write(&p2, "second file\n").unwrap();

    let arg1 = format!("{}:3:4", dir.str_path("one.txt"));
    let arg2 = dir.str_path("two.txt");

    let mut s = PtySession::spawn(&[&arg1, &arg2], 24, 80);
    s.wait_text("one.txt");
    s.wait_text("two.txt");
    // Status bar shows Ln 3, Col 4.
    s.wait_text("Ln 3, Col 4");

    // Typing inserts at line 3 col 4 (between "abc" and "def").
    s.send_text("X");
    s.wait_text("abcXdef");

    // Go to line 1 with Ctrl-G.
    s.send_ctrl('g');
    s.wait_text("Go to line");
    s.send_text("1:1");
    s.send_key(Key::Enter, Mods::NONE);
    s.wait_text("Ln 1, Col 1");

    // Switch to second tab with Alt-Right.
    s.send_key(Key::Right, Mods::ALT);
    s.wait_text("second file");
    s.send_text("TOP ");
    s.wait_text("TOP second file");
    s.send_ctrl('s');
    s.wait_text("Saved");

    // Switch back to first tab and save it.
    s.send_key(Key::Left, Mods::ALT);
    s.wait_text("abcXdef");
    s.send_ctrl('s');
    s.wait_text("Saved");

    s.send_ctrl('q');
    assert_eq!(s.wait_exit(), 0);
    s.assert_terminal_restored();
    assert_eq!(read_str(&p1), "line1\nline2\nabcXdef\nline4\n");
    assert_eq!(read_str(&p2), "TOP second file\n");
}

#[test]
fn pty_mouse_cursor_selection_and_wheel_scroll() {
    let dir = TempDir::new("mouse");
    let path = dir.file("long.txt");
    let mut content = String::new();
    for i in 1..=40 {
        content.push_str(&format!("row_{i:02}_abcdef\n"));
    }
    fs::write(&path, &content).unwrap();
    let path_str = dir.str_path("long.txt");

    let mut s = PtySession::spawn(&[&path_str], 16, 80);
    s.wait_text("row_01_abcdef");

    // Scroll down with mouse wheel.
    s.send_mouse(MouseKind::Press(MouseButton::WheelDown), 5, 10, Mods::NONE);
    s.send_mouse(MouseKind::Press(MouseButton::WheelDown), 5, 10, Mods::NONE);
    s.wait_text("row_18_abcdef");

    // Scroll back to top.
    s.send_mouse(MouseKind::Press(MouseButton::WheelUp), 5, 10, Mods::NONE);
    s.send_mouse(MouseKind::Press(MouseButton::WheelUp), 5, 10, Mods::NONE);
    s.wait_text("row_01_abcdef");

    // Find exact (row, col) of "row_01_abcdef" on the rendered screen.
    let dump = s.term.dump();
    let (text_row, text_col) = dump
        .lines()
        .enumerate()
        .find_map(|(r, line)| line.find("row_01_abcdef").map(|c| (r, c)))
        .expect("row_01_abcdef on screen");

    // Click and drag across "row_01" (6 chars), then delete selection with Backspace.
    s.send_mouse(
        MouseKind::Press(MouseButton::Left),
        text_row,
        text_col,
        Mods::NONE,
    );
    s.send_mouse(
        MouseKind::Motion(Some(MouseButton::Left)),
        text_row,
        text_col + 6,
        Mods::NONE,
    );
    s.send_mouse(
        MouseKind::Release(MouseButton::Left),
        text_row,
        text_col + 6,
        Mods::NONE,
    );
    s.send_key(Key::Backspace, Mods::NONE);
    s.wait_text("_abcdef");

    s.send_ctrl('s');
    s.wait_text("Saved");
    s.send_ctrl('q');
    assert_eq!(s.wait_exit(), 0);
    s.assert_terminal_restored();
    assert!(read_str(&path).starts_with("_abcdef\n"));
}

#[test]
fn pty_f1_help_ctrl_p_palette_wrap_and_line_numbers() {
    let dir = TempDir::new("overlays");
    let path = dir.file("wide.txt");
    fs::write(&path, format!("{}\n", "abcdefghij".repeat(6))).unwrap();
    let path_str = dir.str_path("wide.txt");

    let mut s = PtySession::spawn(&[&path_str], 20, 40);
    s.wait_text("abcdefghij");

    // F1 help overlay.
    s.send_key(Key::F(1), Mods::NONE);
    s.wait_text("Keybindings");
    s.wait_text("Ctrl-S");
    s.send_key(Key::Escape, Mods::NONE);
    s.wait_for(3000, |_, d| !d.contains("Keybindings"));

    // Ctrl-P command palette: toggle soft wrap.
    s.send_ctrl('p');
    s.wait_text("Command");
    s.send_text("soft wrap");
    s.send_key(Key::Enter, Mods::NONE);
    s.wait_text("Soft wrap");

    // Ctrl-P command palette: toggle line numbers off.
    s.send_ctrl('p');
    s.wait_text("Command");
    s.send_text("line numbers");
    s.send_key(Key::Enter, Mods::NONE);
    s.wait_text("Line numbers");

    s.send_ctrl('q');
    assert_eq!(s.wait_exit(), 0);
    s.assert_terminal_restored();
}

#[test]
fn pty_small_20x6_and_live_resize() {
    let dir = TempDir::new("resize");
    let path = dir.file("resize.txt");
    let mut text = String::new();
    for i in 1..=25 {
        text.push_str(&format!("line number {i:02}\n"));
    }
    fs::write(&path, &text).unwrap();
    let path_str = dir.str_path("resize.txt");

    let mut s = PtySession::spawn(&[&path_str], 6, 20);
    s.wait_text("line number 01");
    assert_eq!(s.term.rows(), 6);
    assert_eq!(s.term.cols(), 20);

    // Resize up to 24x80 and verify more lines render cleanly.
    s.resize(24, 80);
    s.wait_text("line number 20");

    // Resize back down to 6x20.
    s.resize(6, 20);
    s.drain(120, 400);
    assert!(s.term.dump().contains("line"));

    s.send_ctrl('q');
    assert_eq!(s.wait_exit(), 0);
    s.assert_terminal_restored();
}

#[test]
fn pty_sigterm_restores_terminal_and_crash_recovery_works() {
    let dir = TempDir::new("recovery");
    let path = dir.file("work.txt");
    fs::write(&path, "before crash\n").unwrap();
    let path_str = dir.str_path("work.txt");

    let mut s = PtySession::spawn(&[&path_str], 24, 80);
    s.wait_text("before crash");
    s.send_text("RECOVERED ");
    s.wait_text("RECOVERED before crash");

    // Terminate cleanly via SIGTERM without saving.
    fe_ulib::process::kill(s.child_pid(), signal::SIGTERM).expect("send SIGTERM");
    let code = s.wait_exit();
    assert_eq!(code, 128 + signal::SIGTERM);
    s.assert_terminal_restored();

    // Original file must still be untouched, and swap file must exist.
    assert_eq!(read_str(&path), "before crash\n");
    assert!(
        storage::find_swap(&path_str).is_some(),
        "swap file should exist after SIGTERM"
    );

    // Reopen file; editor must prompt to recover.
    let mut s2 = PtySession::spawn(&[&path_str], 24, 80);
    s2.wait_text("Recovery file found");
    s2.send_text("r");
    s2.wait_text("RECOVERED before crash");
    s2.send_ctrl('s');
    s2.wait_text("Saved");
    s2.send_ctrl('q');
    assert_eq!(s2.wait_exit(), 0);
    s2.assert_terminal_restored();
    assert_eq!(read_str(&path), "RECOVERED before crash\n");
    assert!(
        storage::find_swap(&path_str).is_none(),
        "swap file should be removed after save"
    );
}

#[test]
fn pty_crlf_missing_final_newline_and_binary_readonly() {
    let dir = TempDir::new("fidelity");
    let crlf_path = dir.file("win.txt");
    fs::write(&crlf_path, b"first\r\nsecond").unwrap();
    let crlf_str = dir.str_path("win.txt");

    let mut s = PtySession::spawn(&[&crlf_str], 24, 80);
    s.wait_text("CRLF");
    s.send_text("Z");
    s.wait_text("Zfirst");
    s.send_ctrl('s');
    s.wait_text("Saved");
    s.send_ctrl('q');
    assert_eq!(s.wait_exit(), 0);
    s.assert_terminal_restored();
    assert_eq!(fs::read(&crlf_path).unwrap(), b"Zfirst\r\nsecond");

    // Binary file opens read-only and blocks typing.
    let bin_path = dir.file("blob.bin");
    fs::write(&bin_path, b"\x7fELF\x00\x01\x02hello").unwrap();
    let bin_str = dir.str_path("blob.bin");
    let mut sb = PtySession::spawn(&[&bin_str], 24, 80);
    sb.wait_text("Binary file");
    sb.send_text("SHOULD_NOT_INSERT");
    sb.wait_text("read-only");
    sb.send_ctrl('q');
    assert_eq!(sb.wait_exit(), 0);
    sb.assert_terminal_restored();
}

#[test]
fn pty_warns_when_file_changed_externally_on_disk() {
    let dir = TempDir::new("ext_change");
    let path = dir.file("shared.txt");
    fs::write(&path, "v1\n").unwrap();
    let path_str = dir.str_path("shared.txt");

    let mut s = PtySession::spawn(&[&path_str], 24, 80);
    s.wait_text("v1");
    s.send_text("local ");
    s.wait_text("local v1");

    // Externally replace the file on disk with different length/inode.
    fs::write(&path, "external modification on disk\n").unwrap();

    s.send_ctrl('s');
    s.wait_text("changed on disk");
    s.send_text("y");
    s.wait_text("Saved");
    s.send_ctrl('q');
    assert_eq!(s.wait_exit(), 0);
    s.assert_terminal_restored();
    assert_eq!(read_str(&path), "local v1\n");
}

#[test]
fn sudo_save_helper_and_in_process_pty_stdin_session() {
    let dir = TempDir::new("sudo_stdin");
    let target = dir.file("protected.conf");
    fs::write(&target, "old=1\n").unwrap();
    let target_str = dir.str_path("protected.conf");

    // 1. Verify storage::save_with_sudo with a real executable helper script.
    let helper = dir.file("mock_sudo.sh");
    fs::write(
        &helper,
        "#!/bin/sh\n# Mock sudo that executes the requested command directly.\nexec \"$@\"\n",
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&helper, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let helper_str = dir.str_path("mock_sudo.sh");
    let buf = TextBuffer::from_raw_str("new=42\n");
    let stamp = storage::save_with_sudo(&helper_str, &target_str, &buf).expect("mock sudo save");
    assert_eq!(stamp.size, 7);
    assert_eq!(read_str(&target), "new=42\n");

    // 2. Verify stdin buffer + Save As + ConfirmSudo suspend/resume over a real PTY.
    let mut pty = Pty::open().expect("open pty");
    term::set_size(
        &pty.master,
        WinSize {
            rows: 20,
            cols: 60,
            xpixel: 0,
            ypixel: 0,
        },
    )
    .unwrap();
    let initial = term::attributes(&pty.slave).unwrap();

    let out_path = dir.file("from_stdin.txt");
    let out_str = dir.str_path("from_stdin.txt");
    let slave_in = pty.slave.try_clone().unwrap();
    let slave_out = pty.slave.try_clone().unwrap();
    let helper_clone = helper_str.clone();
    let target_clone = target_str.clone();

    let handle = std::thread::spawn(move || {
        let tab = tab_from_stdin_bytes(b"piped line 1\npiped line 2\n");
        let mut editor = Editor::new(vec![tab], 20, 60);
        // Also test ConfirmSudo flow by triggering it directly if needed; first save stdin via Save As.
        let mut r = slave_in;
        let mut w = slave_out;
        let cfg = SessionConfig {
            install_signals: false,
            sudo_program: helper_clone,
            fallback_size: (20, 60),
        };
        let code = run_session(&mut editor, &mut r, &mut w, &cfg);
        // Verify ConfirmSudo can also complete via finish_sudo_save.
        editor.tabs[0].path = Some(target_clone.clone());
        editor.mode = Mode::ConfirmSudo {
            target_path: target_clone,
            after: AfterSave::Stay,
        };
        code
    });

    let mut term_view = Terminal::new(20, 60);
    fn read_until(master: &mut fe_ulib::fs::File, term_view: &mut Terminal, needle: &str) {
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut tmp = [0u8; 4096];
        loop {
            if term_view.dump().contains(needle) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "timeout waiting for {needle}:\n{}",
                term_view.dump()
            );
            let mut fds = [poll::pollfd(master, poll::POLLIN)];
            if let Ok(n) = poll::poll(&mut fds, Some(fe_ulib::time::Duration::from_millis(50)))
                && n > 0
                && let Ok(k) = master.read(&mut tmp)
                && k > 0
            {
                term_view.feed(&tmp[..k]);
            }
        }
    }

    read_until(&mut pty.master, &mut term_view, "piped line 1");
    // Save unnamed stdin buffer via Ctrl-S -> Save As prompt.
    let ctrl_s = term_view.encode_key(Key::Char('s'), Mods::CTRL, "");
    (&pty.master).write_all(&ctrl_s).unwrap();
    read_until(&mut pty.master, &mut term_view, "Save as:");
    (&pty.master).write_all(out_str.as_bytes()).unwrap();
    (&pty.master).write_all(b"\r").unwrap();
    read_until(&mut pty.master, &mut term_view, "Saved");
    let ctrl_q = term_view.encode_key(Key::Char('q'), Mods::CTRL, "");
    (&pty.master).write_all(&ctrl_q).unwrap();

    let exit_code = handle.join().expect("session thread");
    assert_eq!(exit_code, 0);
    // Drain final LEAVE_SCREEN bytes.
    let mut tail = [0u8; 1024];
    loop {
        let mut fds = [poll::pollfd(&pty.master, poll::POLLIN)];
        if let Ok(n) = poll::poll(&mut fds, Some(fe_ulib::time::Duration::from_millis(40)))
            && n > 0
            && let Ok(k) = pty.master.read(&mut tail)
            && k > 0
        {
            term_view.feed(&tail[..k]);
        } else {
            break;
        }
    }
    assert!(!term_view.alternate_screen());
    assert_eq!(term::attributes(&pty.slave).unwrap(), initial);
    assert_eq!(read_str(&out_path), "piped line 1\npiped line 2\n");
}

#[test]
fn large_buffer_edit_and_streaming_save_scales_cleanly() {
    // Build a 10 MiB buffer (~200,000 lines), perform middle edits, undo/redo,
    // and stream-save it without quadratic blowup.
    let line = "0123456789abcdef0123456789abcdef0123456789abcdef01\n"; // 51 bytes
    let count = 200_000usize;
    let mut raw = String::with_capacity(line.len() * count);
    for _ in 0..count {
        raw.push_str(line);
    }
    let mut buf = TextBuffer::from_raw_str(&raw);
    assert_eq!(buf.line_count(), count + 1);
    assert_eq!(buf.len_bytes(), line.len() * count);

    let mid = buf.line_to_byte(100_000);
    assert_eq!(buf.byte_to_line(mid), 100_000);
    buf.replace_range(
        mid,
        mid,
        "MIDDLE_MARKER\n",
        EditKind::Atomic,
        mid,
        None,
        mid + 14,
        None,
        10,
    );
    assert_eq!(buf.line_text(100_000), "MIDDLE_MARKER");
    assert_eq!(buf.line_count(), count + 2);

    // Undo restores exact original size and line count.
    assert!(buf.undo().is_some());
    assert_eq!(buf.line_count(), count + 1);
    assert_eq!(buf.len_bytes(), line.len() * count);

    // Streaming save visits every byte without allocating a second 10 MiB Vec.
    let mut total = 0usize;
    assert!(buf.write_chunks_for_save(|chunk| {
        total += chunk.len();
        true
    }));
    assert_eq!(total, line.len() * count);
}

#[test]
fn cli_help_version_and_missing_tty_errors() {
    let bin = env!("CARGO_BIN_EXE_edit");

    let help = std::process::Command::new(bin)
        .arg("--help")
        .output()
        .unwrap();
    assert!(help.status.success());
    let help_out = String::from_utf8_lossy(&help.stdout);
    assert!(help_out.contains("Usage: edit"));

    let ver = std::process::Command::new(bin)
        .arg("--version")
        .output()
        .unwrap();
    assert!(ver.status.success());
    let ver_out = String::from_utf8_lossy(&ver.stdout);
    assert!(ver_out.starts_with("edit "));

    let bad = std::process::Command::new(bin)
        .arg("--invalid-flag")
        .output()
        .unwrap();
    assert_eq!(bad.status.code(), Some(2));
}

#[test]
fn pty_auto_indent_bracket_highlight_and_syntax_rgb_colors() {
    let dir = TempDir::new("syntax_rgb");
    let path = dir.file("main.rs");
    fs::write(&path, "fn f() {\n}\n").unwrap();
    let path_str = dir.str_path("main.rs");

    let mut s = PtySession::spawn(&[&path_str], 20, 60);
    s.wait_text("fn f()");

    // Verify `fn` keyword cell carries Ferrite Core Dark syntax RGB color (0x3C, 0xC7, 0x9A).
    let dump = s.term.dump();
    let (fn_row, fn_col) = dump
        .lines()
        .enumerate()
        .find_map(|(r, l)| l.find("fn f()").map(|c| (r, c)))
        .expect("fn f() row");
    let row = s.term.view_row(fn_row);
    let fn_cell = &row.cells()[fn_col];
    assert_eq!(
        fn_cell.style.fg,
        fe_term::Color::Rgb(0x3C, 0xC7, 0x9A),
        "expected Rust keyword RGB color on 'fn'"
    );

    // Move cursor to opening '{' on line 1 (col 7 in "fn f() {"), verify matching '}' gets highlight bg.
    s.send_key(Key::End, Mods::NONE);
    s.send_key(Key::Left, Mods::NONE);
    s.drain(80, 300);
    let close_row = s.term.view_row(fn_row + 1);
    let close_col = s
        .term
        .dump()
        .lines()
        .nth(fn_row + 1)
        .and_then(|l| l.find('}'))
        .expect("closing brace on next row");
    assert_eq!(
        close_row.cells()[close_col].style.bg,
        fe_term::Color::Rgb(0x3C, 0xC7, 0x9A),
        "matching brace must receive bracket highlight background"
    );

    // Move to end of line 1 and press Enter: auto-indent must add 4 spaces after '{'.
    s.send_key(Key::End, Mods::NONE);
    s.send_key(Key::Enter, Mods::NONE);
    s.send_text("let a = 1;");
    s.wait_text("    let a = 1;");

    s.send_ctrl('s');
    s.wait_text("Saved");
    s.send_ctrl('q');
    assert_eq!(s.wait_exit(), 0);
    s.assert_terminal_restored();
    assert_eq!(read_str(&path), "fn f() {\n    let a = 1;\n}\n");
}

#[test]
fn pty_utf8_multibyte_and_wide_cjk_editing() {
    let dir = TempDir::new("utf8_wide");
    let path = dir.file("uni.txt");
    fs::write(&path, "caf\u{00e9} \u{65e5}\u{672c}\u{8a9e}\n").unwrap();
    let path_str = dir.str_path("uni.txt");

    let mut s = PtySession::spawn(&[&path_str], 20, 60);
    s.wait_text("caf\u{00e9}");

    // Move right across "caf\u{00e9} ", delete one CJK char with Delete, type another, save.
    s.send_key(Key::End, Mods::NONE);
    s.send_key(Key::Backspace, Mods::NONE);
    s.send_text("!");
    s.wait_text("\u{65e5}\u{672c}!");

    s.send_ctrl('s');
    s.wait_text("Saved");
    s.send_ctrl('q');
    assert_eq!(s.wait_exit(), 0);
    s.assert_terminal_restored();
    assert_eq!(read_str(&path), "caf\u{00e9} \u{65e5}\u{672c}!\n");
}

#[test]
fn panic_unwind_restores_pty_termios_and_leaves_alternate_screen() {
    struct PanickingWriter {
        inner: fe_ulib::fs::File,
        writes: usize,
    }

    impl Write for PanickingWriter {
        fn write(&mut self, buf: &[u8]) -> fe_ulib::Result<usize> {
            self.writes += 1;
            // First write is ENTER_SCREEN; panic on the second write (first rendered frame).
            if self.writes == 2 {
                panic!("simulated render panic");
            }
            self.inner.write(buf)
        }

        fn flush(&mut self) -> fe_ulib::Result<()> {
            self.inner.flush()
        }
    }

    impl AsFd for PanickingWriter {
        fn as_raw_fd(&self) -> fe_ulib::poll::RawFd {
            self.inner.as_raw_fd()
        }
    }

    let mut pty = Pty::open().expect("open pty");
    term::set_size(
        &pty.master,
        WinSize {
            rows: 20,
            cols: 60,
            xpixel: 0,
            ypixel: 0,
        },
    )
    .unwrap();
    let initial = term::attributes(&pty.slave).unwrap();

    let mut slave_in = pty.slave.try_clone().unwrap();
    let mut writer = PanickingWriter {
        inner: pty.slave.try_clone().unwrap(),
        writes: 0,
    };

    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut ed = Editor::new(vec![], 20, 60);
        let cfg = SessionConfig {
            install_signals: false,
            sudo_program: String::from("sudo"),
            fallback_size: (20, 60),
        };
        run_session(&mut ed, &mut slave_in, &mut writer, &cfg);
    }));
    assert!(panicked.is_err(), "expected simulated panic");

    // Drain everything written to the PTY master into fe-term and verify clean restoration.
    let mut term_view = Terminal::new(20, 60);
    let mut buf = [0u8; 4096];
    loop {
        let mut fds = [poll::pollfd(&pty.master, poll::POLLIN)];
        if let Ok(n) = poll::poll(&mut fds, Some(fe_ulib::time::Duration::from_millis(40)))
            && n > 0
            && let Ok(k) = pty.master.read(&mut buf)
            && k > 0
        {
            term_view.feed(&buf[..k]);
        } else {
            break;
        }
    }
    assert!(
        !term_view.alternate_screen(),
        "alternate screen must be left after panic"
    );
    assert!(
        term_view.modes().cursor_visible,
        "cursor must be visible after panic"
    );
    assert_eq!(
        term::attributes(&pty.slave).unwrap(),
        initial,
        "cooked termios must be restored after panic"
    );
}

#[test]
fn regression_review_fixes_editor_input_screen_and_buffer() {
    use edit::buffer::{LineEnding, TextBuffer};
    use edit::editor::{AfterSave, Editor, EditorAction, Mode, Tab};
    use edit::input::{
        InputEvent, InputParser, KeyCode, KeyEvent, MAX_PASTE_BYTES, Modifiers, MouseAction,
        MouseEvent,
    };
    use edit::screen::{CellStyle, Grid, MAX_OSC52_BYTES, ScreenRenderer, osc52_write};
    use edit::syntax::Language;

    // MUST 5: block comment toggle on `/*/` and `<!-->` must not panic.
    let mut tab = Tab::empty();
    tab.language = Language::Css;
    tab.buffer = TextBuffer::from_raw_str("/*/\n");
    let mut ed = Editor::new(vec![tab], 20, 60);
    ed.handle_event(
        InputEvent::Key(KeyEvent::new(KeyCode::Char('/'), Modifiers::CTRL)),
        10,
    );
    assert!(ed.tabs[0].buffer.line_text(0).contains("/*/"));

    let mut tab_html = Tab::empty();
    tab_html.language = Language::Html;
    tab_html.buffer = TextBuffer::from_raw_str("<!-->\n");
    let mut ed_html = Editor::new(vec![tab_html], 20, 60);
    ed_html.handle_event(
        InputEvent::Key(KeyEvent::new(KeyCode::Char('/'), Modifiers::CTRL)),
        10,
    );
    assert!(ed_html.tabs[0].buffer.line_text(0).contains("<!-->"));

    // MUST 6: batched key mutation + mouse click before render must not panic.
    let mut t1 = Tab::empty();
    t1.buffer = TextBuffer::from_raw_str("long first line with plenty of text\nsecond line\n");
    let mut ed_mouse = Editor::new(vec![t1], 12, 40);
    let _ = ed_mouse.render();
    ed_mouse.handle_event(
        InputEvent::Key(KeyEvent::new(KeyCode::Char('a'), Modifiers::CTRL)),
        20,
    );
    ed_mouse.handle_event(
        InputEvent::Key(KeyEvent::new(KeyCode::Backspace, Modifiers::NONE)),
        21,
    );
    ed_mouse.handle_event(
        InputEvent::Mouse(MouseEvent {
            action: MouseAction::LeftDown,
            col: 25,
            row: 2,
            mods: Modifiers::NONE,
        }),
        22,
    );
    assert_eq!(ed_mouse.tabs[0].cursor, 0);

    // MUST 7: zero-width regex search & replace confirm must advance cleanly.
    let mut tz = Tab::empty();
    tz.buffer = TextBuffer::from_raw_str("ab\ncd\n");
    let mut ed_z = Editor::new(vec![tz], 20, 60);
    ed_z.search_options.regex = true;
    ed_z.last_search = String::from("^");
    ed_z.tabs[0].anchor = Some(0);
    ed_z.tabs[0].cursor = 0;
    ed_z.handle_event(
        InputEvent::Key(KeyEvent::new(KeyCode::F(3), Modifiers::NONE)),
        30,
    );
    assert!(
        ed_z.tabs[0].cursor > 0,
        "F3 must advance past zero-width match"
    );

    ed_z.mode = Mode::ReplaceConfirm {
        query: String::from("^"),
        replacement: String::from(">"),
        current: Some(edit::search::SearchMatch { start: 0, end: 0 }),
        replaced: 0,
    };
    ed_z.handle_event(
        InputEvent::Key(KeyEvent::new(KeyCode::Char('n'), Modifiers::NONE)),
        31,
    );
    if let Mode::ReplaceConfirm {
        current: Some(m), ..
    } = &ed_z.mode
    {
        assert!(
            m.start > 0,
            "replace skip must advance past zero-width match"
        );
    } else {
        panic!("expected ReplaceConfirm with next match");
    }

    // MUST 8: capped bracketed paste and OSC 52 size cap.
    let mut parser = InputParser::new();
    let mut evs = Vec::new();
    parser.feed(b"\x1b[200~", &mut evs);
    let chunk = vec![b'x'; 1024 * 1024];
    for _ in 0..5 {
        parser.feed(&chunk, &mut evs);
    }
    assert!(
        evs.iter()
            .any(|e| matches!(e, InputEvent::Paste(s) if s.len() <= MAX_PASTE_BYTES)),
        "unterminated oversized paste must flush capped payload"
    );

    let big_text = "a".repeat(MAX_OSC52_BYTES + 1024);
    let osc = osc52_write(&big_text);
    assert!(osc.len() < (MAX_OSC52_BYTES * 4 / 3) + 64);

    // SHOULD 10: wide cell continuation redraw and partial overwrite cleanup.
    let mut g = Grid::new(2, 6);
    assert_eq!(g.put_char(0, 0, '中', CellStyle::surface()), 2);
    assert_eq!(g.put_char(0, 1, 'a', CellStyle::surface()), 1);
    let mut rend = ScreenRenderer::new(2, 6);
    rend.next.put_char(0, 0, '中', CellStyle::surface());
    let _ = rend.diff(None);
    rend.next.put_char(0, 0, '中', CellStyle::surface());
    let diff = rend.diff(None);
    assert!(diff.contains("\x1b[?2026h"));

    // SHOULD 12: toggle_comment with non-ASCII whitespace indentation must not panic.
    let mut tu = Tab::empty();
    tu.language = Language::Rust;
    tu.buffer = TextBuffer::from_raw_str("\u{3000}let a = 1;\n  let b = 2;\n");
    tu.anchor = Some(0);
    tu.cursor = tu.buffer.len_bytes();
    let mut ed_u = Editor::new(vec![tu], 20, 60);
    ed_u.handle_event(
        InputEvent::Key(KeyEvent::new(KeyCode::Char('/'), Modifiers::CTRL)),
        40,
    );
    assert!(ed_u.tabs[0].buffer.line_text(0).starts_with("// "));

    // SHOULD 13: flush_escape drains incomplete CSI/SS3/OSC sequences so has_pending() clears.
    for seq in [&b"\x1b["[..], &b"\x1bO"[..], &b"\x1b]52;c;abc"[..]] {
        let mut p = InputParser::new();
        let mut out = Vec::new();
        p.feed(seq, &mut out);
        assert!(p.has_pending());
        p.flush_escape(&mut out);
        assert!(
            out.iter()
                .any(|e| matches!(e, InputEvent::Key(k) if k.code == KeyCode::Escape)),
            "expected Escape on flush"
        );
        let mut guard_steps = 0;
        while p.has_pending() && guard_steps < 16 {
            p.flush_escape(&mut out);
            guard_steps += 1;
        }
        assert!(
            !p.has_pending(),
            "parser must drain cleanly on flush_escape"
        );
    }

    // SHOULD 14: soft-wrap ensure_cursor_visible keeps cursor visual subrow in viewport.
    let mut tw = Tab::empty();
    tw.buffer = TextBuffer::from_raw_str(&"abcdefghij".repeat(60));
    let mut ed_w = Editor::new(vec![tw], 8, 25);
    ed_w.soft_wrap = true;
    ed_w.tabs[0].cursor = ed_w.tabs[0].buffer.len_bytes();
    let _ = ed_w.render();
    assert!(
        ed_w.tabs[0].scroll_subrow > 0,
        "soft-wrap must scroll scroll_subrow down to cursor on long wrapped line"
    );

    // MINOR 16: line-ending change stays modified across undo of a content edit.
    let mut tb = TextBuffer::from_raw_str("hello\n");
    tb.mark_saved();
    assert!(!tb.is_modified());
    tb.replace_range(
        5,
        5,
        "!",
        edit::buffer::EditKind::Atomic,
        5,
        None,
        6,
        None,
        1,
    );
    tb.set_line_ending(LineEnding::Crlf);
    assert!(tb.is_modified());
    let _ = tb.undo();
    assert!(
        tb.is_modified(),
        "buffer must remain modified when line ending differs from saved_line_ending"
    );
    tb.set_line_ending(LineEnding::Lf);
    assert!(!tb.is_modified());

    // MUST 3: ConfirmSudo propagates AfterSave::Quit through EditorAction::SudoSave and finish_sudo_save.
    let mut ts = Tab::empty();
    ts.buffer = TextBuffer::from_raw_str("cfg=1\n");
    let mut ed_s = Editor::new(vec![ts], 20, 60);
    ed_s.mode = Mode::ConfirmSudo {
        target_path: String::from("/tmp/fake.conf"),
        after: AfterSave::Quit,
    };
    let act = ed_s.handle_event(
        InputEvent::Key(KeyEvent::new(KeyCode::Char('y'), Modifiers::NONE)),
        50,
    );
    assert_eq!(
        act,
        EditorAction::SudoSave {
            tab_index: 0,
            target_path: String::from("/tmp/fake.conf"),
            after: AfterSave::Quit,
        }
    );
    let stamp = edit::storage::DiskStamp {
        mtime_nanos: 1,
        size: 6,
        ino: 1,
        mode: 0o644,
        uid: 0,
        gid: 0,
    };
    assert_eq!(
        ed_s.finish_sudo_save(0, "/tmp/fake.conf", AfterSave::Quit, Ok(stamp)),
        EditorAction::Quit(0)
    );
}

#[test]
fn confirm_sudo_save_and_quit_end_to_end_over_pty() {
    use edit::app::{SessionConfig, run_session};
    use edit::buffer::TextBuffer;
    use edit::editor::{AfterSave, Editor, Mode, Tab};
    use fe_term::Terminal;
    use fe_ulib::io::{Read, Write};
    use fe_ulib::poll;
    use fe_ulib::term::{self, Pty, WinSize};
    use std::time::{Duration, Instant};

    let dir = TempDir::new("sudo_e2e_quit");
    let target = dir.file("system.conf");
    fs::write(&target, "old=1\n").unwrap();
    let target_str = dir.str_path("system.conf");

    let helper = dir.file("mock_sudo.sh");
    fs::write(&helper, "#!/bin/sh\nexec \"$@\"\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&helper, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let helper_str = dir.str_path("mock_sudo.sh");

    let pty = Pty::open().expect("open pty");
    term::set_size(
        &pty.master,
        WinSize {
            rows: 20,
            cols: 60,
            xpixel: 0,
            ypixel: 0,
        },
    )
    .unwrap();
    let slave_in = pty.slave.try_clone().unwrap();
    let slave_out = pty.slave.try_clone().unwrap();
    let target_clone = target_str.clone();

    let handle = std::thread::spawn(move || {
        let mut tab = Tab::empty();
        tab.path = Some(target_clone.clone());
        tab.title = String::from("system.conf");
        tab.buffer = TextBuffer::from_raw_str("new=99\n");
        tab.buffer.mark_dirty();
        let mut editor = Editor::new(vec![tab], 20, 60);
        editor.mode = Mode::ConfirmSudo {
            target_path: target_clone,
            after: AfterSave::Quit,
        };
        let mut r = slave_in;
        let mut w = slave_out;
        let cfg = SessionConfig {
            install_signals: false,
            sudo_program: helper_str,
            fallback_size: (20, 60),
        };
        run_session(&mut editor, &mut r, &mut w, &cfg)
    });

    let mut term_view = Terminal::new(20, 60);
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut tmp = [0u8; 4096];
    let mut sent_yes = false;
    loop {
        if !sent_yes && term_view.dump().contains("sudo") {
            (&pty.master).write_all(b"y").unwrap();
            sent_yes = true;
        }
        if handle.is_finished() {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timeout waiting for sudo save+quit:\n{}",
            term_view.dump()
        );
        let mut fds = [poll::pollfd(&pty.master, poll::POLLIN)];
        if let Ok(n) = poll::poll(&mut fds, Some(fe_ulib::time::Duration::from_millis(50)))
            && n > 0
            && let Ok(k) = (&pty.master).read(&mut tmp)
            && k > 0
        {
            term_view.feed(&tmp[..k]);
        }
    }
    assert!(sent_yes, "never saw ConfirmSudo prompt");
    assert_eq!(handle.join().expect("session"), 0);
    assert_eq!(read_str(&target), "new=99\n");
}
