//! Terminal lifecycle, CLI argument parsing and main event loop.

use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use fe_ulib::fs::OpenOptions;
use fe_ulib::io::{Read, Write};
use fe_ulib::poll::{self, AsFd, RawFd};
use fe_ulib::time::{Duration, Instant};
use fe_ulib::{Errno, eprintln, println, signal, term};

use crate::buffer::{MAX_FILE_BYTES, is_binary_bytes};
use crate::editor::{Editor, EditorAction, Tab, parse_file_location};
use crate::input::{InputEvent, InputParser};
use crate::screen::{self, ENTER_SCREEN, LEAVE_SCREEN};
use crate::storage;

/// Help text printed for `-h` / `--help`.
pub const HELP_TEXT: &str = "\
Usage: edit [OPTIONS] [FILE[:LINE[:COL]] ...]

Terminal text editor for Ferrite OS.

Options:
  -h, --help             Show this help message and exit
  -V, --version          Show version information and exit
  -r, --read-only        Open files in read-only mode
  -w, --wrap             Enable soft line wrapping
      --no-line-numbers  Hide line numbers
  --                     Treat remaining arguments as file names

Pass '-' to read initial buffer contents from standard input.
Press F1 inside the editor to view all keybindings.
";

/// Parsed file or standard-input operand from the command line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InputArg {
    /// Read initial buffer from standard input (`-`).
    Stdin,
    /// Open a file path with optional 1-based line and column.
    File {
        /// Path to open.
        path: String,
        /// Optional 1-based line number.
        line: Option<usize>,
        /// Optional 1-based column number.
        col: Option<usize>,
    },
}

/// Parsed command-line options.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CliOptions {
    /// Print help and exit.
    pub show_help: bool,
    /// Print version and exit.
    pub show_version: bool,
    /// Open initial tabs read-only.
    pub read_only: bool,
    /// Enable soft wrap on startup.
    pub soft_wrap: bool,
    /// Show line numbers on startup.
    pub show_line_numbers: bool,
    /// File or stdin operands in order.
    pub inputs: Vec<InputArg>,
}

/// Parse command-line arguments (including `argv[0]`).
pub fn parse_args(args: &[String]) -> Result<CliOptions, String> {
    let mut opts = CliOptions {
        show_help: false,
        show_version: false,
        read_only: false,
        soft_wrap: false,
        show_line_numbers: true,
        inputs: Vec::new(),
    };
    let mut after_double_dash = false;
    for arg in args.iter().skip(1) {
        if !after_double_dash && arg == "--" {
            after_double_dash = true;
            continue;
        }
        if !after_double_dash && arg.starts_with('-') && arg.len() > 1 {
            match arg.as_str() {
                "-h" | "--help" => opts.show_help = true,
                "-V" | "--version" => opts.show_version = true,
                "-r" | "--read-only" => opts.read_only = true,
                "-w" | "--wrap" => opts.soft_wrap = true,
                "--no-line-numbers" => opts.show_line_numbers = false,
                _ => return Err(format!("unknown option: {arg}")),
            }
            continue;
        }
        if !after_double_dash && arg == "-" {
            opts.inputs.push(InputArg::Stdin);
        } else {
            let (path, line, col) = parse_file_location(arg);
            opts.inputs.push(InputArg::File { path, line, col });
        }
    }
    Ok(opts)
}

/// Runtime configuration for [`run_session`].
#[derive(Clone, Debug)]
pub struct SessionConfig {
    /// Install `SIGWINCH`, `SIGTERM`, `SIGHUP`, `SIGINT` and `SIGPIPE` handlers.
    pub install_signals: bool,
    /// Helper program invoked for privileged saves on `EACCES`/`EPERM`.
    pub sudo_program: String,
    /// Fallback `(rows, cols)` used if terminal size cannot be queried.
    pub fallback_size: (usize, usize),
}

impl Default for SessionConfig {
    fn default() -> Self {
        let sudo_program = fe_ulib::env::var("FERRITE_EDIT_SUDO")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| String::from("sudo"));
        Self {
            install_signals: true,
            sudo_program,
            fallback_size: (24, 80),
        }
    }
}

/// Thin wrapper so [`TerminalGuard`] can borrow any `Write + AsFd` handle.
struct BorrowedOut<'a, W>(&'a mut W);

impl<W: Write> Write for BorrowedOut<'_, W> {
    fn write(&mut self, buf: &[u8]) -> fe_ulib::Result<usize> {
        self.0.write(buf)
    }

    fn flush(&mut self) -> fe_ulib::Result<()> {
        self.0.flush()
    }
}

impl<W: AsFd> AsFd for BorrowedOut<'_, W> {
    fn as_raw_fd(&self) -> RawFd {
        self.0.as_raw_fd()
    }
}

/// RAII guard that enters raw mode and alternate screen and restores both on drop.
struct TerminalGuard<'a, W: Write + AsFd> {
    raw: Option<term::RawMode>,
    out: BorrowedOut<'a, W>,
    entered: bool,
}

impl<'a, W: Write + AsFd> TerminalGuard<'a, W> {
    fn enter(tty_in: &impl AsFd, out: &'a mut W) -> Result<Self, Errno> {
        let raw = term::RawMode::enable(tty_in)?;
        let mut guard = Self {
            raw: Some(raw),
            out: BorrowedOut(out),
            entered: false,
        };
        guard.out.write_all(ENTER_SCREEN)?;
        guard.out.flush()?;
        guard.entered = true;
        Ok(guard)
    }

    fn suspend(&mut self) {
        if self.entered {
            let _ = self.out.write_all(LEAVE_SCREEN);
            let _ = self.out.flush();
            self.entered = false;
        }
        let _ = self.raw.take();
    }

    fn resume(&mut self, tty_in: &impl AsFd) -> Result<(), Errno> {
        let raw = term::RawMode::enable(tty_in)?;
        self.raw = Some(raw);
        self.out.write_all(ENTER_SCREEN)?;
        self.out.flush()?;
        self.entered = true;
        Ok(())
    }

    fn write_all(&mut self, bytes: &[u8]) -> Result<(), Errno> {
        self.out.write_all(bytes)?;
        self.out.flush()
    }
}

impl<W: Write + AsFd> Drop for TerminalGuard<'_, W> {
    fn drop(&mut self) {
        self.suspend();
    }
}

/// Query terminal size `(rows, cols)` from either descriptor, with fallback.
fn query_size(
    primary: &impl AsFd,
    secondary: &impl AsFd,
    fallback: (usize, usize),
) -> (usize, usize) {
    let ws = term::size(primary).or_else(|_| term::size(secondary));
    match ws {
        Ok(s) if s.rows > 0 && s.cols > 0 => ((s.rows as usize).max(6), (s.cols as usize).max(20)),
        _ => (fallback.0.max(6), fallback.1.max(20)),
    }
}

/// Read up to [`MAX_FILE_BYTES`] from a stream, failing with `EFBIG` if larger.
pub fn read_stream_bounded<R: Read>(reader: &mut R) -> Result<Vec<u8>, Errno> {
    let mut data = Vec::new();
    let mut chunk = vec![0u8; 16_384];
    loop {
        match reader.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                if data.len().saturating_add(n) > MAX_FILE_BYTES {
                    return Err(Errno::EFBIG);
                }
                data.extend_from_slice(&chunk[..n]);
            }
            Err(Errno::EINTR) => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(data)
}

/// Build a [`Tab`] from raw bytes read from standard input.
pub fn tab_from_stdin_bytes(bytes: &[u8]) -> Tab {
    let is_binary = is_binary_bytes(bytes);
    let text = String::from_utf8_lossy(bytes);
    Tab::from_stdin(&text, is_binary)
}

/// Run an interactive editing session over explicit terminal descriptors.
///
/// The terminal is placed in raw mode and alternate screen on entry and is
/// restored unconditionally on normal exit, error, signal or panic unwind.
pub fn run_session<R: Read + AsFd, W: Write + AsFd>(
    editor: &mut Editor,
    input: &mut R,
    output: &mut W,
    config: &SessionConfig,
) -> i32 {
    if config.install_signals {
        let _ = signal::notify(signal::SIGWINCH);
        let _ = signal::notify(signal::SIGTERM);
        let _ = signal::notify(signal::SIGHUP);
        let _ = signal::notify(signal::SIGINT);
        let _ = signal::notify(signal::SIGQUIT);
        let _ = signal::ignore(signal::SIGPIPE);
    }

    let (init_rows, init_cols) = query_size(output, input, config.fallback_size);
    editor.resize(init_rows, init_cols);

    let mut guard = match TerminalGuard::enter(input, output) {
        Ok(g) => g,
        Err(e) => {
            eprintln!("edit: cannot enable raw terminal mode: {e}");
            return 1;
        }
    };

    let mut parser = InputParser::new();
    let mut events: Vec<InputEvent> = Vec::with_capacity(32);
    // 8192 bytes matches fe_ulib's BufReader buffer size so stdin reads bypass internal buffering.
    let mut read_buf = vec![0u8; 8192];
    let started = Instant::now();

    loop {
        let now_ms = started.elapsed().as_millis() as u64;

        if editor.dirty {
            let frame = editor.render();
            if !frame.is_empty() && guard.write_all(frame.as_bytes()).is_err() {
                editor.flush_swap_files(true, now_ms);
                return 1;
            }
        }

        let timeout = if parser.has_pending() {
            Duration::from_millis(25)
        } else {
            Duration::from_millis(100)
        };

        let mut fds = [poll::pollfd(input, poll::POLLIN)];
        match poll::poll(&mut fds, Some(timeout)) {
            Ok(0) => {
                if parser.has_pending() {
                    parser.flush_escape(&mut events);
                }
            }
            Ok(_) => {
                let revents = fds[0].revents;
                if revents & poll::POLLIN != 0 {
                    match input.read(&mut read_buf) {
                        Ok(0) => {
                            editor.flush_swap_files(true, now_ms);
                            return 0;
                        }
                        Ok(n) => parser.feed(&read_buf[..n], &mut events),
                        Err(Errno::EINTR | Errno::EAGAIN) => {}
                        Err(_) => {
                            editor.flush_swap_files(true, now_ms);
                            return 1;
                        }
                    }
                } else if revents & (poll::POLLHUP | poll::POLLERR | poll::POLLNVAL) != 0 {
                    editor.flush_swap_files(true, now_ms);
                    return 0;
                }
            }
            Err(Errno::EINTR) => {}
            Err(_) => {
                editor.flush_swap_files(true, now_ms);
                return 1;
            }
        }

        let now_ms = started.elapsed().as_millis() as u64;

        if config.install_signals {
            while let Some(sig) = signal::take() {
                if sig == signal::SIGWINCH {
                    let (r, c) = query_size(&guard.out, input, config.fallback_size);
                    if r != editor.rows || c != editor.cols {
                        editor.resize(r, c);
                    }
                } else if sig == signal::SIGTERM
                    || sig == signal::SIGHUP
                    || sig == signal::SIGINT
                    || sig == signal::SIGQUIT
                {
                    editor.flush_swap_files(true, now_ms);
                    return 128 + sig;
                }
            }
        }

        // Also detect terminal resize when SIGWINCH was not delivered to this process group.
        let (cur_rows, cur_cols) = query_size(&guard.out, input, (editor.rows, editor.cols));
        if cur_rows != editor.rows || cur_cols != editor.cols {
            editor.resize(cur_rows, cur_cols);
        }

        for ev in events.drain(..) {
            match editor.handle_event(ev, now_ms) {
                EditorAction::None => {}
                EditorAction::Quit(code) => {
                    return code;
                }
                EditorAction::CopyOsc52(text) => {
                    let seq = screen::osc52_write(&text);
                    let _ = guard.write_all(seq.as_bytes());
                }
                EditorAction::SudoSave {
                    tab_index,
                    target_path,
                } => {
                    guard.suspend();
                    let result = storage::save_with_sudo(
                        &config.sudo_program,
                        &target_path,
                        &editor.tabs[tab_index].buffer,
                    );
                    if guard.resume(input).is_err() {
                        editor.flush_swap_files(true, now_ms);
                        return 1;
                    }
                    let (r, c) = query_size(&guard.out, input, config.fallback_size);
                    editor.resize(r, c);
                    editor.finish_sudo_save(tab_index, &target_path, result);
                }
            }
        }

        editor.flush_swap_files(false, now_ms);
    }
}

/// Format a human-readable error message for opening a file.
fn format_open_error(file_path: &str, err: Errno) -> String {
    if err == Errno::EFBIG {
        format!("edit: {file_path}: file exceeds 100 MiB limit")
    } else if err == Errno::EISDIR {
        format!("edit: {file_path}: is a directory")
    } else {
        format!("edit: {file_path}: {err}")
    }
}

/// Top-level entry point called by `main`.
pub fn run(args: Vec<String>) -> i32 {
    let opts = match parse_args(&args) {
        Ok(o) => o,
        Err(msg) => {
            eprintln!("edit: {msg}");
            eprintln!("Try 'edit --help' for more information.");
            return 2;
        }
    };

    if opts.show_help {
        println!("{HELP_TEXT}");
        return 0;
    }
    if opts.show_version {
        println!("edit {}", env!("CARGO_PKG_VERSION"));
        return 0;
    }

    let mut tabs = Vec::new();
    let mut used_stdin = false;
    let mut cached_stdin: Option<Vec<u8>> = None;

    for arg in &opts.inputs {
        match arg {
            InputArg::Stdin => {
                used_stdin = true;
                if cached_stdin.is_none() {
                    let mut stdin = fe_ulib::io::stdin();
                    match read_stream_bounded(&mut stdin) {
                        Ok(bytes) => cached_stdin = Some(bytes),
                        Err(e) => {
                            eprintln!("{}", format_open_error("-", e));
                            return 1;
                        }
                    }
                }
                if let Some(ref bytes) = cached_stdin {
                    let mut tab = tab_from_stdin_bytes(bytes);
                    if opts.read_only {
                        tab.read_only = true;
                    }
                    tabs.push(tab);
                }
            }
            InputArg::File { path, line, col } => match Tab::open_file(path, *line, *col) {
                Ok(mut tab) => {
                    if opts.read_only {
                        tab.read_only = true;
                    }
                    tabs.push(tab);
                }
                Err(e) => {
                    eprintln!("{}", format_open_error(path, e));
                    return 1;
                }
            },
        }
    }

    let mut editor = Editor::new(tabs, 24, 80);
    editor.soft_wrap = opts.soft_wrap;
    editor.show_line_numbers = opts.show_line_numbers;

    let config = SessionConfig::default();
    let mut stdin = fe_ulib::io::stdin();
    let mut stdout = fe_ulib::io::stdout();

    if used_stdin || !stdin.is_terminal() {
        let mut tty = match OpenOptions::new().read(true).write(true).open("/dev/tty") {
            Ok(f) => f,
            Err(e) => {
                eprintln!("edit: cannot open /dev/tty for interactive input: {e}");
                return 1;
            }
        };
        if stdout.is_terminal() {
            return run_session(&mut editor, &mut tty, &mut stdout, &config);
        }
        let mut tty_out = match tty.try_clone() {
            Ok(f) => f,
            Err(e) => {
                eprintln!("edit: cannot clone /dev/tty descriptor: {e}");
                return 1;
            }
        };
        return run_session(&mut editor, &mut tty, &mut tty_out, &config);
    }

    if !stdout.is_terminal() {
        let mut tty_out = match OpenOptions::new().write(true).open("/dev/tty") {
            Ok(f) => f,
            Err(e) => {
                eprintln!("edit: standard output is not a terminal: {e}");
                return 1;
            }
        };
        return run_session(&mut editor, &mut stdin, &mut tty_out, &config);
    }

    run_session(&mut editor, &mut stdin, &mut stdout, &config)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(items: &[&str]) -> Vec<String> {
        items.iter().map(|v| String::from(*v)).collect()
    }

    #[test]
    fn parses_flags_stdin_and_locations() {
        let opts = parse_args(&s(&[
            "edit",
            "-r",
            "-w",
            "--no-line-numbers",
            "-",
            "missing_file_for_test.rs:12:5",
            "--",
            "-literal.txt",
        ]))
        .unwrap();
        assert!(opts.read_only);
        assert!(opts.soft_wrap);
        assert!(!opts.show_line_numbers);
        assert_eq!(opts.inputs.len(), 3);
        assert_eq!(opts.inputs[0], InputArg::Stdin);
        assert_eq!(
            opts.inputs[1],
            InputArg::File {
                path: String::from("missing_file_for_test.rs"),
                line: Some(12),
                col: Some(5),
            }
        );
        assert_eq!(
            opts.inputs[2],
            InputArg::File {
                path: String::from("-literal.txt"),
                line: None,
                col: None,
            }
        );
    }

    #[test]
    fn rejects_unknown_option() {
        let err = parse_args(&s(&["edit", "--nope"])).unwrap_err();
        assert!(err.contains("--nope"));
    }

    #[test]
    fn help_and_version_flags_work() {
        let h = parse_args(&s(&["edit", "--help"])).unwrap();
        assert!(h.show_help);
        let v = parse_args(&s(&["edit", "-V"])).unwrap();
        assert!(v.show_version);
    }

    #[test]
    fn stdin_bytes_detect_binary_and_keep_crlf() {
        let tab = tab_from_stdin_bytes(b"one\r\ntwo");
        assert!(!tab.is_binary);
        assert!(!tab.read_only);
        assert_eq!(tab.buffer.to_bytes_for_save(), b"one\r\ntwo");

        let bin = tab_from_stdin_bytes(b"abc\0def");
        assert!(bin.is_binary);
        assert!(bin.read_only);
    }
}
