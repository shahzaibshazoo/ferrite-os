//! Unit and pseudo-terminal (`Pty`) integration tests for Track 7 interactive
//! shell features.

use alloc::collections::BTreeMap;
use fe_ulib::io::{Read, Write};
use fe_ulib::poll::AsFd;
use fe_ulib::prelude::*;
use fe_ulib::sync::RwLock;
use fe_ulib::term::{self, Pty, WinSize};
use fe_ulib::{env, fs, io, path, poll, process, rand, signal, thread, time};

use super::complete::{self, CandidateKind, QuoteMode};
use super::editor::{self, LineEditor, ReadOutcome};
use super::highlight;
use super::history::{DEFAULT_MAX_ENTRIES, History};
use super::prompt;
use super::{format_prompt, load_startup_files, run_repl_loop};
use crate::ast::{Command, Function, Program};
use crate::shell::{Flow, Opt, Shell};

static PTY_SIGNAL_LOCK: RwLock<()> = RwLock::new(());

struct TempDir {
    path: String,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        let base = env::temp_dir();
        let dir = path::join(&base, &format!("sh-t07-{tag}-{:016x}", rand::u64()));
        fs::create_dir_all(&dir).unwrap();
        Self { path: dir }
    }

    fn join(&self, name: &str) -> String {
        path::join(&self.path, name)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn strip_ansi(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' && chars.peek() == Some(&'[') {
            chars.next();
            for c in chars.by_ref() {
                if ('\x40'..='\x7e').contains(&c) {
                    break;
                }
            }
            continue;
        }
        out.push(ch);
    }
    out
}

fn make_test_shell() -> Shell {
    let mut shell = Shell::new("sh".into());
    shell.opts.set(Opt::Interactive, true);
    let _ = shell.vars.set("PS1", "$ ".into());
    let _ = shell.vars.set("PS2", "> ".into());
    let _ = shell.vars.set("USER", "ferrite".into());
    let _ = shell.vars.set("HOSTNAME", "pi4.local".into());
    let _ = shell.vars.set("HOME", "/home/ferrite".into());
    let _ = shell.vars.set("PWD", "/home/ferrite/work".into());
    let _ = shell.vars.set("EUID", "1000".into());
    shell
}

/// Drive a `LineEditor` over a real `Pty`, sending `chunks` with optional
/// delays or resize actions on the master side while continuously draining
/// terminal output.
enum MasterAction {
    Send(Vec<u8>),
    SleepMs(u64),
    Resize(u16, u16),
    WaitFor(Vec<u8>),
    SendSignal(i32),
}

fn run_pty_session(
    shell: &mut Shell,
    initial_size: (u16, u16),
    actions: Vec<MasterAction>,
) -> (ReadOutcome, String) {
    let _shared = PTY_SIGNAL_LOCK.read().unwrap();
    run_pty_session_unlocked(shell, initial_size, actions)
}

fn run_pty_session_unlocked(
    shell: &mut Shell,
    initial_size: (u16, u16),
    actions: Vec<MasterAction>,
) -> (ReadOutcome, String) {
    let pty = Pty::open().unwrap();
    let initial_ws = WinSize {
        rows: initial_size.0,
        cols: initial_size.1,
        xpixel: 0,
        ypixel: 0,
    };
    term::set_size(&pty.master, initial_ws).unwrap();
    let cooked_before = term::attributes(&pty.slave).unwrap();

    let master = pty.master;
    let slave = pty.slave;
    let slave_fd = slave.as_raw_fd();
    let editor_done = alloc::sync::Arc::new(core::sync::atomic::AtomicBool::new(false));
    let editor_done_driver = alloc::sync::Arc::clone(&editor_done);

    let driver = thread::spawn(move || {
        let mut captured = Vec::new();
        let drain_until =
            |m: &fs::File, out: &mut Vec<u8>, max_wait: Duration, stop: &dyn Fn(&[u8]) -> bool| {
                let deadline = time::Instant::now() + max_wait;
                loop {
                    if stop(out) {
                        break;
                    }
                    let rem = deadline.saturating_duration_since(time::Instant::now());
                    if rem.is_zero() {
                        break;
                    }
                    match poll::wait_readable(&m, Some(rem.min(Duration::from_millis(10)))) {
                        Ok(true) => {
                            let mut buf = [0u8; 512];
                            match (&*m).read(&mut buf) {
                                Ok(0) => break,
                                Ok(n) => out.extend_from_slice(&buf[..n]),
                                Err(_) => break,
                            }
                        }
                        _ => {
                            if time::Instant::now() >= deadline {
                                break;
                            }
                        }
                    }
                }
            };
        let drain = |m: &fs::File, out: &mut Vec<u8>, wait_ms: u64| {
            drain_until(m, out, Duration::from_millis(wait_ms), &|_| false);
        };

        // Wait for initial prompt and raw mode activation instead of relying on a fixed sleep.
        drain_until(&master, &mut captured, Duration::from_secs(5), &|buf| {
            !buf.is_empty()
        });
        drain(&master, &mut captured, 20);

        for action in actions {
            match action {
                MasterAction::Send(bytes) => {
                    let _ = (&master).write_all(&bytes);
                    drain(&master, &mut captured, 25);
                }
                MasterAction::SleepMs(ms) => {
                    drain(&master, &mut captured, ms);
                }
                MasterAction::Resize(rows, cols) => {
                    let _ = term::set_size(
                        &master,
                        WinSize {
                            rows,
                            cols,
                            xpixel: 0,
                            ypixel: 0,
                        },
                    );
                    drain(&master, &mut captured, 90);
                }
                MasterAction::WaitFor(needle) => {
                    let want = String::from_utf8_lossy(&needle).into_owned();
                    drain_until(&master, &mut captured, Duration::from_secs(5), &|buf| {
                        strip_ansi(&String::from_utf8_lossy(buf)).contains(&want)
                    });
                }
                MasterAction::SendSignal(sig) => {
                    let me = process::id() as i32;
                    let _ = process::kill(me, sig);
                    // Wait until the editor handles the signal and returns before closing the PTY.
                    drain_until(&master, &mut captured, Duration::from_secs(10), &|_| {
                        editor_done_driver.load(core::sync::atomic::Ordering::Acquire)
                    });
                }
            }
        }

        // Drain final output written as the editor exits.
        drain(&master, &mut captured, 60);
        drop(master);
        String::from_utf8_lossy(&captured).into_owned()
    });

    let mut ed = LineEditor::new(slave_fd, slave_fd);
    let outcome = ed.read_command(shell);
    editor_done.store(true, core::sync::atomic::Ordering::Release);

    // Terminal raw mode must always be restored before returning.
    let cooked_after = term::attributes(&slave).unwrap();
    assert_eq!(cooked_after, cooked_before, "raw mode was not restored");

    drop(slave);
    let output = driver.join().unwrap();
    (outcome, output)
}

// =========================================================================
// 1. History unit tests
// =========================================================================

#[test]
fn history_capacity_dedup_and_histcontrol() {
    assert_eq!(DEFAULT_MAX_ENTRIES, 1000);

    let mut h = History::new(3);
    assert!(h.is_empty());
    assert_eq!(h.max_entries(), 3);

    // Empty/whitespace-only skipped.
    h.push("   \t ".into()).unwrap();
    assert!(h.is_empty());

    // Consecutive duplicates deduplicated by default.
    h.push("echo one".into()).unwrap();
    h.push("echo one".into()).unwrap();
    assert_eq!(h.len(), 1);

    h.push("echo two".into()).unwrap();
    h.push("echo three".into()).unwrap();
    h.push("echo four".into()).unwrap();
    assert_eq!(h.len(), 3);
    assert_eq!(h.entries(), &["echo two", "echo three", "echo four"]);
    assert_eq!(h.get(0), Some("echo two"));
    assert_eq!(h.get(2), Some("echo four"));
    assert_eq!(h.get(3), None);

    // HISTCONTROL=ignorespace
    h.push_with_control(" secret".into(), Some("ignorespace"))
        .unwrap();
    assert_eq!(h.len(), 3);
    assert_eq!(h.get(2), Some("echo four"));

    // HISTCONTROL=erasedups moves duplicate to newest slot.
    h.push_with_control("echo two".into(), Some("erasedups"))
        .unwrap();
    assert_eq!(h.entries(), &["echo three", "echo four", "echo two"]);

    // HISTCONTROL=ignoreboth
    h.push_with_control(" hidden".into(), Some("ignoreboth"))
        .unwrap();
    h.push_with_control("echo two".into(), Some("ignoreboth"))
        .unwrap();
    assert_eq!(h.entries(), &["echo three", "echo four", "echo two"]);

    // Explicit empty HISTCONTROL allows consecutive duplicates and leading space.
    h.push_with_control("echo two".into(), Some("")).unwrap();
    assert_eq!(h.entries(), &["echo four", "echo two", "echo two"]);

    // Shrink capacity trims oldest entries.
    h.set_max_entries(2);
    assert_eq!(h.entries(), &["echo two", "echo two"]);

    h.clear();
    assert!(h.is_empty());
}

#[test]
fn history_search_suggest_and_multiline_round_trip() {
    let tmp = TempDir::new("history");
    let hist_path = tmp.join(".sh_history");

    let mut h = History::new(50);
    h.push("git status".into()).unwrap();
    h.push("echo café 漢字".into()).unwrap();
    h.push("if true; then\n  echo \"a\\nb\"\nfi".into())
        .unwrap();
    h.push("git commit -m 'init'".into()).unwrap();
    h.push("echo backslash \\".into()).unwrap();

    assert_eq!(h.search_prefix("git"), vec![3, 0]);
    assert_eq!(h.search_substr("echo"), vec![4, 2, 1]);
    assert_eq!(h.suggest("git "), Some("commit -m 'init'"));
    assert_eq!(h.suggest("if true"), Some("; then"));
    assert_eq!(h.suggest("git status"), None);

    h.save(&hist_path).unwrap();

    let mut loaded = History::new(50);
    loaded.load(&hist_path).unwrap();
    assert_eq!(loaded.entries(), h.entries());

    // Loading a missing file reports an explicit error.
    let missing = tmp.join("does-not-exist");
    assert!(loaded.load(&missing).is_err());
}

// =========================================================================
// 2. Prompt formatting unit tests
// =========================================================================

#[test]
fn prompt_escapes_width_and_default_status() {
    let mut shell = make_test_shell();
    shell.history.push("cmd1".into()).unwrap();
    shell.history.push("cmd2".into()).unwrap();
    shell.line = 4;
    shell.status = 42;

    let rendered = format_prompt(&mut shell, r"\u@\h (\H) \w [\W] \$ \! \# $? \\").unwrap();
    assert_eq!(
        rendered,
        "ferrite@pi4 (pi4.local) ~/work [work] $ 3 5 42 \\"
    );

    // Root sigil `#`
    let _ = shell.vars.set("EUID", "0".into());
    assert_eq!(format_prompt(&mut shell, r"\$").unwrap(), "#");
    let _ = shell.vars.set("EUID", "1000".into());

    // Home exact match and root directory
    let _ = shell.vars.set("PWD", "/home/ferrite".into());
    assert_eq!(format_prompt(&mut shell, r"\w:\W").unwrap(), "~:~");
    let _ = shell.vars.set("PWD", "/".into());
    assert_eq!(format_prompt(&mut shell, r"\w:\W").unwrap(), "/:/");

    // Non-printing brackets stripped from output and excluded from visible width.
    let info = prompt::render_prompt(&mut shell, r"\[\e[32m\]hi\[\e[0m\]\$ ").unwrap();
    assert_eq!(info.text, "\x1b[32mhi\x1b[0m$ ");
    assert_eq!(info.last_line_width, 4); // "hi$ "

    // Multiline prompt splits prefix_lines and last_line cleanly.
    let multi = prompt::render_prompt(&mut shell, r"\u@\h\n\[\e[36m\]>\[\e[0m\] ").unwrap();
    assert_eq!(multi.prefix_lines, "ferrite@pi4\n");
    assert_eq!(multi.last_line, "\x1b[36m>\x1b[0m ");
    assert_eq!(multi.last_line_width, 2);

    // Time/date escapes produce well-formed strings.
    let _ = shell.vars.set("TZ", "UTC".into());
    let td = format_prompt(&mut shell, r"\t|\T|\@|\d|\D{%Y}").unwrap();
    let parts: Vec<&str> = td.split('|').collect();
    assert_eq!(parts.len(), 5);
    assert_eq!(parts[0].len(), 8); // HH:MM:SS
    assert_eq!(parts[1].len(), 8); // HH:MM:SS
    assert!(parts[2].ends_with("AM") || parts[2].ends_with("PM"));
    assert_eq!(parts[4].len(), 4); // YYYY

    // Default prompt hides status on 0 and displays status badge on non-zero.
    let ok_ps1 = prompt::default_ps1(0);
    let err_ps1 = prompt::default_ps1(127);
    assert!(!ok_ps1.contains("[0]"));
    assert!(err_ps1.contains("[127]"));
}

// =========================================================================
// 3. Startup files unit tests
// =========================================================================

#[test]
fn startup_files_ignore_missing_and_tolerate_exec_errors() {
    let _guard = crate::TEST_PROCESS_LOCK.lock().unwrap();
    let tmp = TempDir::new("startup");
    let mut shell = make_test_shell();
    let _ = shell.vars.set("HOME", tmp.path.clone());
    shell.opts.set(Opt::Login, true);
    shell.opts.set(Opt::Interactive, true);

    // Missing ~/.profile and ~/.shrc must not fail.
    assert!(load_startup_files(&mut shell).is_ok());

    // An existing ~/.shrc (or $ENV) is read without crashing even if execution
    // reports an error.
    let custom_rc = tmp.join("custom.rc");
    fs::write(&custom_rc, "FOO=bar\n").unwrap();
    let _ = shell.vars.set("ENV", "~/custom.rc".into());
    assert!(load_startup_files(&mut shell).is_ok());

    // A directory at ENV path is ignored cleanly.
    let dir_rc = tmp.join("rc_dir");
    fs::create_dir(&dir_rc).unwrap();
    let _ = shell.vars.set("ENV", dir_rc);
    assert!(load_startup_files(&mut shell).is_ok());
}

// =========================================================================
// 4. Syntax highlighting unit tests
// =========================================================================

#[test]
fn highlight_preserves_input_and_classifies_tokens() {
    let mut shell = make_test_shell();
    shell.aliases.insert("ll".into(), "ls -l".into());
    shell.functions.insert(
        "myfn".into(),
        Rc::new(Function {
            name: "myfn".into(),
            body: Command::Simple(crate::ast::Simple::default()),
            source: "myfn() { :; }".into(),
        }),
    );

    let samples = [
        "echo 'hello' \"world $USER\" # comment",
        "if true; then ll 2>&1 | myfn; fi",
        "FOO=1 BAR=\"a ${HOME}\" nonexistent_cmd_xyz",
        "for x in a b; do echo $((x + 1)); done",
        "echo 'unclosed",
        "echo \"héllo 漢字\" && true",
        "cat <<EOF\nline1\nEOF",
    ];
    for sample in samples {
        let colored = highlight::highlight(&shell, sample);
        assert_eq!(strip_ansi(&colored), sample, "lost text on: {sample}");
    }

    let c1 = highlight::highlight(&shell, "echo 'hi' \"a $USER\" # note");
    assert!(c1.contains(highlight::COLOR_BUILTIN));
    assert!(c1.contains(highlight::COLOR_STRING));
    assert!(c1.contains(highlight::COLOR_VARIABLE));
    assert!(c1.contains(highlight::COLOR_COMMENT));

    let c2 = highlight::highlight(&shell, "if true; then nonexistent_cmd_xyz 2>&1; fi");
    assert!(c2.contains(highlight::COLOR_KEYWORD));
    assert!(c2.contains(highlight::COLOR_ERROR));
    assert!(c2.contains(highlight::COLOR_REDIR));
    assert!(c2.contains(highlight::COLOR_OPERATOR));

    let c3 = highlight::highlight(&shell, "ll && myfn");
    assert!(c3.contains(highlight::COLOR_COMMAND));
}

// =========================================================================
// 5. Tab completion unit tests
// =========================================================================

#[test]
fn completion_covers_commands_paths_variables_and_options() {
    let tmp = TempDir::new("complete");
    let bin_dir = tmp.join("bin");
    fs::create_dir(&bin_dir).unwrap();
    let exe = path::join(&bin_dir, "ferrite_tool");
    fs::write(&exe, "#!/bin/sh\n").unwrap();
    fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).unwrap();
    let non_exe = path::join(&bin_dir, "ferrite_note");
    fs::write(&non_exe, "plain").unwrap();
    fs::set_permissions(&non_exe, fs::Permissions::from_mode(0o644)).unwrap();

    fs::write(&tmp.join("alpha_one.txt"), "1").unwrap();
    fs::write(&tmp.join("alpha_two.txt"), "2").unwrap();
    fs::write(&tmp.join("my file.txt"), "3").unwrap();
    fs::write(&tmp.join(".hidden"), "4").unwrap();
    fs::create_dir(&tmp.join("subdir")).unwrap();

    let mut shell = make_test_shell();
    let _ = shell.vars.set("PATH", bin_dir);
    let _ = shell.vars.set("MY_CUSTOM_VAR", "val".into());
    shell.aliases.insert("ferrite_alias".into(), "echo".into());
    shell.functions.insert(
        "ferrite_fn".into(),
        Rc::new(Function {
            name: "ferrite_fn".into(),
            body: Command::Simple(crate::ast::Simple::default()),
            source: "ferrite_fn() { :; }".into(),
        }),
    );

    // Command completion: finds executable, alias, function, ignores non-executable.
    let res = complete::complete(&shell, "ferrite_", 8);
    let displays: Vec<&str> = res.candidates.iter().map(|c| c.display.as_str()).collect();
    assert_eq!(displays, &["ferrite_alias", "ferrite_fn", "ferrite_tool"]);

    // Variable completion: `$MY_` and `${MY_`
    let v1 = complete::complete(&shell, "echo dir/$MY_C", 14);
    assert_eq!(v1.replace_start, 9);
    assert_eq!(v1.candidates.len(), 1);
    assert_eq!(v1.candidates[0].replacement, "$MY_CUSTOM_VAR");
    assert_eq!(v1.candidates[0].kind, CandidateKind::Variable);

    let v2 = complete::complete(&shell, "echo ${MY_C", 11);
    assert_eq!(v2.candidates[0].replacement, "${MY_CUSTOM_VAR}");

    // Single-quoted `$` does not trigger variable completion.
    let v3 = complete::complete(&shell, "echo '$MY_C", 11);
    assert!(
        v3.candidates
            .iter()
            .all(|c| c.kind != CandidateKind::Variable)
    );

    // Builtin option completion.
    let opts = complete::complete(&shell, "history -", 9);
    let opt_names: Vec<&str> = opts.candidates.iter().map(|c| c.display.as_str()).collect();
    assert!(opt_names.contains(&"-c") && opt_names.contains(&"-w"));

    // File path completion with space escaping and directory slash.
    let p_space = format!("cat {}/my", tmp.path);
    let r_space = complete::complete(&shell, &p_space, p_space.len());
    assert_eq!(r_space.candidates.len(), 1);
    assert_eq!(
        r_space.candidates[0].replacement,
        format!("{}/my\\ file.txt", tmp.path)
    );
    assert!(r_space.candidates[0].append_space);

    let p_dir = format!("cd {}/sub", tmp.path);
    let r_dir = complete::complete(&shell, &p_dir, p_dir.len());
    assert_eq!(r_dir.candidates.len(), 1);
    assert_eq!(r_dir.candidates[0].display, "subdir/");
    assert!(!r_dir.candidates[0].append_space);
    assert_eq!(r_dir.candidates[0].kind, CandidateKind::Directory);

    // Double-quoted path does not backslash-escape spaces.
    let p_dq = format!("cat \"{}/my", tmp.path);
    let r_dq = complete::complete(&shell, &p_dq, p_dq.len());
    assert_eq!(r_dq.quote, QuoteMode::Double);
    assert_eq!(
        r_dq.candidates[0].replacement,
        format!("{}/my file.txt", tmp.path)
    );

    // Dotfiles hidden unless prefix starts with `.`.
    let p_all = format!("ls {}/", tmp.path);
    let r_all = complete::complete(&shell, &p_all, p_all.len());
    assert!(!r_all.candidates.iter().any(|c| c.display == ".hidden"));
    let p_dot = format!("ls {}/.", tmp.path);
    let r_dot = complete::complete(&shell, &p_dot, p_dot.len());
    assert!(r_dot.candidates.iter().any(|c| c.display == ".hidden"));

    // Longest common prefix across multiple matches.
    let p_multi = format!("cat {}/al", tmp.path);
    let r_multi = complete::complete(&shell, &p_multi, p_multi.len());
    assert_eq!(r_multi.candidates.len(), 2);
    assert_eq!(
        complete::longest_common_prefix(&r_multi.candidates),
        format!("{}/alpha_", tmp.path)
    );
}

// =========================================================================
// 6. Non-TTY fallback unit test
// =========================================================================

#[test]
fn non_tty_reads_multiline_and_eof() {
    let (reader, mut writer) = io::pipe().unwrap();
    let (_sink_r, sink_w) = io::pipe().unwrap();
    writer
        .write_all(b"echo one\nif true; then\n  echo two\nfi\n")
        .unwrap();
    drop(writer);

    let mut shell = make_test_shell();
    shell.opts.set(Opt::Interactive, false);

    let r1 = editor::read_non_tty_command(reader.as_raw_fd(), sink_w.as_raw_fd(), &mut shell);
    assert_eq!(r1, ReadOutcome::Line("echo one".into()));

    let r2 = editor::read_non_tty_command(reader.as_raw_fd(), sink_w.as_raw_fd(), &mut shell);
    assert_eq!(
        r2,
        ReadOutcome::Line("if true; then\n  echo two\nfi".into())
    );

    let r3 = editor::read_non_tty_command(reader.as_raw_fd(), sink_w.as_raw_fd(), &mut shell);
    assert_eq!(r3, ReadOutcome::Eof);
}

// =========================================================================
// 7. Pseudo-terminal (Pty) integration tests
// =========================================================================

#[test]
fn pty_utf8_editing_emacs_keys_and_kill_ring() {
    let mut shell = make_test_shell();
    // Sequence:
    // 1. Type "héllo 漢字 wrld"
    // 2. Left 3 -> before 'r', insert 'o' -> "héllo 漢字 world"
    // 3. Ctrl-A (Home), Alt-F (after "héllo"), Ctrl-W (kill "héllo"),
    //    Ctrl-E (End), insert " ", Ctrl-Y (yank "héllo") -> " 漢字 world héllo"
    // 4. Home, Delete (remove leading space) -> "漢字 world héllo"
    // 5. Ctrl-T on last two chars ("lo" -> "ol") -> "漢字 world hélol"
    // 6. Ctrl-L (clear screen), Enter
    let actions = vec![
        MasterAction::Send("héllo 漢字 wrld".as_bytes().to_vec()),
        MasterAction::Send(b"\x1b[D\x1b[D\x1b[Do".to_vec()),
        MasterAction::Send(b"\x01\x1bf\x17\x05 \x19".to_vec()),
        MasterAction::Send(b"\x1b[H\x1b[3~\x05\x14\x0c\r".to_vec()),
    ];

    let (outcome, out) = run_pty_session(&mut shell, (24, 80), actions);
    assert_eq!(outcome, ReadOutcome::Line("漢字 world hélol".into()));
    assert!(out.contains("\x1b[2J\x1b[H"), "Ctrl-L did not clear screen");
    assert!(out.contains("\x1b[?2004h"), "bracketed paste not enabled");
    assert!(out.contains("\x1b[?2004l"), "bracketed paste not disabled");
}

#[test]
fn pty_kill_to_end_and_start_and_yank_pop() {
    let mut shell = make_test_shell();
    // Type "alpha beta gamma", Alt-B (before gamma), Ctrl-K (kill "gamma"),
    // Ctrl-U (kill "alpha beta "), insert "start ", Ctrl-Y (yank "alpha beta "),
    // Alt-Y (cycle kill ring -> "gamma"), Enter.
    let actions = vec![
        MasterAction::Send(b"alpha beta gamma".to_vec()),
        MasterAction::Send(b"\x1bb\x0b".to_vec()),
        MasterAction::Send(b"\x1b[D".to_vec()), // break consecutive-kill merge
        MasterAction::Send(b"\x05\x15".to_vec()),
        MasterAction::Send(b"start \x19\x1by\r".to_vec()),
    ];
    let (outcome, _out) = run_pty_session(&mut shell, (24, 80), actions);
    assert_eq!(outcome, ReadOutcome::Line("start gamma".into()));
}

#[test]
fn pty_multiline_continuation_uses_ps2() {
    let mut shell = make_test_shell();
    let actions = vec![
        MasterAction::Send(b"if true; then\r".to_vec()),
        MasterAction::Send(b"  echo ok\r".to_vec()),
        MasterAction::Send(b"fi\r".to_vec()),
    ];
    let (outcome, out) = run_pty_session(&mut shell, (24, 80), actions);
    assert_eq!(
        outcome,
        ReadOutcome::Line("if true; then\n  echo ok\nfi".into())
    );
    assert!(out.contains("> "), "PS2 continuation prompt missing");

    // Trailing backslash continuation also waits for next line.
    let actions2 = vec![
        MasterAction::Send(b"echo foo \\\r".to_vec()),
        MasterAction::Send(b"bar\r".to_vec()),
    ];
    let (outcome2, _out2) = run_pty_session(&mut shell, (24, 80), actions2);
    assert_eq!(outcome2, ReadOutcome::Line("echo foo \\\nbar".into()));
    let _ = BTreeMap::<String, String>::new();
    assert!(editor::command_needs_more_lines(
        "echo 'unclosed",
        &shell.aliases
    ));
}

#[test]
fn pty_history_prefix_search_and_autosuggestion_accept() {
    let mut shell = make_test_shell();
    shell.history.push("git status".into()).unwrap();
    shell.history.push("echo hello".into()).unwrap();
    shell.history.push("git commit -m ok".into()).unwrap();
    shell.history.push("ls -la".into()).unwrap();

    // Prefix search with Up/Down, then accept dim autosuggestion with Right.
    let actions = vec![
        MasterAction::Send(b"git".to_vec()),
        // Up -> "git commit -m ok", Up -> "git status", Down -> "git commit -m ok", Down -> "git"
        MasterAction::Send(b"\x1b[A\x1b[A\x1b[B\x1b[B".to_vec()),
        // Right accepts dim inline autosuggestion (" commit -m ok")
        MasterAction::Send(b"\x1b[C\r".to_vec()),
    ];
    let (outcome, out) = run_pty_session(&mut shell, (24, 80), actions);
    assert_eq!(outcome, ReadOutcome::Line("git commit -m ok".into()));
    assert!(
        out.contains("\x1b[2;37m"),
        "dim inline autosuggestion ANSI style missing"
    );
}

#[test]
fn pty_ctrl_r_incremental_reverse_search() {
    let mut shell = make_test_shell();
    shell.history.push("echo alpha_item".into()).unwrap();
    shell.history.push("printf target_one".into()).unwrap();
    shell.history.push("echo target_two".into()).unwrap();

    // Ctrl-R, type "target", Ctrl-R again to select older "printf target_one", Enter.
    let actions = vec![
        MasterAction::Send(b"\x12target".to_vec()),
        MasterAction::Send(b"\x12\r".to_vec()),
    ];
    let (outcome, out) = run_pty_session(&mut shell, (24, 80), actions);
    assert_eq!(outcome, ReadOutcome::Line("printf target_one".into()));
    assert!(
        out.contains("(reverse-i-search)'target': "),
        "reverse-i-search prompt missing"
    );
}

#[test]
fn pty_completion_menu_cycles_and_accepts() {
    let tmp = TempDir::new("pty-menu");
    fs::write(&tmp.join("alpha_one.txt"), "1").unwrap();
    fs::write(&tmp.join("alpha_two.txt"), "2").unwrap();

    let mut shell = make_test_shell();
    let typed = format!("cat {}/alpha_", tmp.path);
    // Tab 1 opens menu & selects alpha_one.txt; Tab 2 selects alpha_two.txt;
    // Enter 1 accepts menu choice + space; Enter 2 submits line.
    let actions = vec![
        MasterAction::Send(typed.into_bytes()),
        MasterAction::Send(b"\t".to_vec()),
        MasterAction::Send(b"\t".to_vec()),
        MasterAction::Send(b"\r".to_vec()),
        MasterAction::Send(b"\r".to_vec()),
    ];
    let (outcome, out) = run_pty_session(&mut shell, (24, 80), actions);
    assert_eq!(
        outcome,
        ReadOutcome::Line(format!("cat {}/alpha_two.txt ", tmp.path))
    );
    assert!(
        out.contains("\x1b[7m"),
        "completion menu reverse-video highlight missing"
    );
}

#[test]
fn pty_bracketed_paste_does_not_execute_early() {
    let mut shell = make_test_shell();
    let actions = vec![
        MasterAction::Send(b"\x1b[200~echo first\necho second\x1b[201~".to_vec()),
        MasterAction::Send(b" # ok\r".to_vec()),
    ];
    let (outcome, _out) = run_pty_session(&mut shell, (24, 80), actions);
    assert_eq!(
        outcome,
        ReadOutcome::Line("echo first\necho second # ok".into())
    );
}

#[test]
fn pty_ctrl_c_cancels_and_ctrl_d_returns_eof() {
    let mut shell = make_test_shell();
    let actions_cancel = vec![
        MasterAction::Send(b"if true; then\recho mid".to_vec()),
        MasterAction::Send(b"\x03".to_vec()),
    ];
    let (outcome_cancel, out_cancel) = run_pty_session(&mut shell, (24, 80), actions_cancel);
    assert_eq!(outcome_cancel, ReadOutcome::Interrupted);
    assert!(out_cancel.contains("^C"), "Ctrl-C marker missing");

    let actions_eof = vec![MasterAction::Send(b"\x04".to_vec())];
    let (outcome_eof, _out_eof) = run_pty_session(&mut shell, (24, 80), actions_eof);
    assert_eq!(outcome_eof, ReadOutcome::Eof);
}

#[test]
fn pty_window_resize_triggers_clean_redraw() {
    let mut shell = make_test_shell();
    let long_prefix = "echo 0123456789abcdef0123456789abcdef012345";
    let actions = vec![
        MasterAction::Send(long_prefix.as_bytes().to_vec()),
        MasterAction::Resize(24, 25),
        MasterAction::SleepMs(60),
        MasterAction::Send(b"_end\r".to_vec()),
    ];
    let (outcome, out) = run_pty_session(&mut shell, (24, 80), actions);
    assert_eq!(outcome, ReadOutcome::Line(format!("{long_prefix}_end")));
    // Narrowing to 25 columns wraps the 50-char line onto multiple rows, so
    // redraws must move the cursor back up with CSI <n>A.
    assert!(
        out.contains("\x1b[1A") || out.contains("\x1b[2A"),
        "expected wrapped-row cursor repositioning after resize"
    );
}

#[test]
fn parse_validates_returned_multiline_program() {
    let mut shell = make_test_shell();
    let actions = vec![
        MasterAction::Send(b"for x in 1 2; do\r".to_vec()),
        MasterAction::Send(b"echo $x\r".to_vec()),
        MasterAction::Send(b"done\r".to_vec()),
    ];
    let (outcome, _out) = run_pty_session(&mut shell, (24, 80), actions);
    let ReadOutcome::Line(src) = outcome else {
        panic!("expected complete multiline command");
    };
    let prog: Program = crate::parse::parse(&src).unwrap();
    assert_eq!(prog.items.len(), 1);
}

#[test]
fn pty_grapheme_ctrl_d_nonempty_and_word_kills() {
    let mut shell = make_test_shell();
    // "e\u{0301} alpha-beta" -> Left skips combining cluster? Move to start,
    // Ctrl-D deletes whole combining cluster "e\u{0301}", Ctrl-D deletes space,
    // Ctrl-Right jumps past "alpha", Alt-D kills "-beta", Enter.
    let actions = vec![
        MasterAction::Send("e\u{0301} alpha-beta".as_bytes().to_vec()),
        MasterAction::Send(b"\x01\x04\x04".to_vec()),
        MasterAction::Send(b"\x1b[1;5C\x1bd\r".to_vec()),
    ];
    let (outcome, _out) = run_pty_session(&mut shell, (24, 80), actions);
    assert_eq!(outcome, ReadOutcome::Line("alpha".into()));
}

#[test]
fn pty_end_accepts_autosuggestion_and_ctrl_g_cancels_rsearch() {
    let mut shell = make_test_shell();
    shell.history.push("echo first_match".into()).unwrap();
    shell.history.push("echo second_match".into()).unwrap();

    // Type "ec", enter Ctrl-R, type "first", cancel with Ctrl-G (restores "ec"),
    // press End to accept autosuggestion "ho second_match", Enter.
    let actions = vec![
        MasterAction::Send(b"ec".to_vec()),
        MasterAction::Send(b"\x12first\x07".to_vec()),
        MasterAction::Send(b"\x1b[F\r".to_vec()),
    ];
    let (outcome, _out) = run_pty_session(&mut shell, (24, 80), actions);
    assert_eq!(outcome, ReadOutcome::Line("echo second_match".into()));
}

#[test]
fn pty_completion_menu_backtab_and_escape_cancel() {
    let tmp = TempDir::new("pty-menu-esc");
    fs::write(&tmp.join("item_a.txt"), "a").unwrap();
    fs::write(&tmp.join("item_b.txt"), "b").unwrap();
    fs::write(&tmp.join("item_c.txt"), "c").unwrap();

    let mut shell = make_test_shell();
    let typed = format!("cat {}/item_", tmp.path);
    // Tab opens menu (item_a), Shift-Tab wraps to item_c, Escape cancels back
    // to original prefix, then type "b.txt" and Enter.
    let actions = vec![
        MasterAction::Send(typed.into_bytes()),
        MasterAction::Send(b"\t\x1b[Z".to_vec()),
        MasterAction::Send(b"\x1b".to_vec()),
        MasterAction::SleepMs(40),
        MasterAction::Send(b"b.txt\r".to_vec()),
    ];
    let (outcome, _out) = run_pty_session(&mut shell, (24, 80), actions);
    assert_eq!(
        outcome,
        ReadOutcome::Line(format!("cat {}/item_b.txt", tmp.path))
    );
}

#[test]
fn history_save_does_not_follow_or_clobber_symlink() {
    let tmp = TempDir::new("hist-symlink");
    let victim = tmp.join("victim.txt");
    fs::write(&victim, "untouched secret\n").unwrap();
    fs::set_permissions(&victim, fs::Permissions::from_mode(0o644)).unwrap();

    let hist_link = tmp.join(".sh_history");
    fs::symlink(&victim, &hist_link).unwrap();

    let mut hist = History::new(32);
    hist.push("echo leaked".into()).unwrap();

    assert!(
        hist.save(&hist_link).is_err(),
        "saving through a symlink must be refused"
    );
    assert_eq!(
        fs::read_to_string(&victim).unwrap(),
        "untouched secret\n",
        "symlink target content was clobbered"
    );
    assert_eq!(
        fs::metadata(&victim).unwrap().mode() & 0o777,
        0o644,
        "symlink target mode was modified"
    );

    let dangling_target = tmp.join("should_not_exist.txt");
    let dangling_link = tmp.join(".sh_history_dangling");
    fs::symlink(&dangling_target, &dangling_link).unwrap();
    assert!(
        hist.save(&dangling_link).is_err(),
        "saving through a dangling symlink must be refused"
    );
    assert!(
        !fs::exists(&dangling_target),
        "dangling symlink target should not be created"
    );
}

#[test]
fn history_load_survives_invalid_utf8_lines() {
    let tmp = TempDir::new("hist-utf8");
    let hist_file = tmp.join(".sh_history");
    fs::write(
        &hist_file,
        b"echo valid_one\n\xff\xfe bad_utf8\necho valid_two\n",
    )
    .unwrap();

    let mut hist = History::new(32);
    hist.load(&hist_file).unwrap();
    assert_eq!(hist.entries(), &["echo valid_one", "echo valid_two"]);
}

struct SignalRestore {
    sigs: Vec<i32>,
}

impl Drop for SignalRestore {
    fn drop(&mut self) {
        while signal::take().is_some() {}
        for &sig in &self.sigs {
            let _ = signal::default(sig);
        }
        while signal::take().is_some() {}
    }
}

#[test]
fn pty_signal_propagation_preserves_usr1_and_sigint() {
    let _exclusive = PTY_SIGNAL_LOCK.write().unwrap();
    let _restore = SignalRestore {
        sigs: vec![signal::SIGUSR1, signal::SIGINT],
    };
    while signal::take().is_some() {}
    signal::notify(signal::SIGUSR1).unwrap();
    signal::notify(signal::SIGINT).unwrap();

    let mut shell = make_test_shell();

    // Delivering SIGUSR1 while polling at the prompt must surface
    // ReadOutcome::Signal(SIGUSR1) instead of swallowing it.
    let (outcome_usr1, _out_usr1) = run_pty_session_unlocked(
        &mut shell,
        (24, 80),
        vec![
            MasterAction::Send(b"echo waiting".to_vec()),
            MasterAction::WaitFor(b"echo waiting".to_vec()),
            MasterAction::SendSignal(signal::SIGUSR1),
        ],
    );
    assert_eq!(outcome_usr1, ReadOutcome::Signal(signal::SIGUSR1));

    // Delivering external SIGINT while polling at the prompt must surface
    // ReadOutcome::Signal(SIGINT) so installed INT traps can run.
    let (outcome_int, out_int) = run_pty_session_unlocked(
        &mut shell,
        (24, 80),
        vec![
            MasterAction::Send(b"echo idle".to_vec()),
            MasterAction::WaitFor(b"echo idle".to_vec()),
            MasterAction::SendSignal(signal::SIGINT),
        ],
    );
    assert_eq!(outcome_int, ReadOutcome::Signal(signal::SIGINT));
    assert!(out_int.contains("^C"), "SIGINT marker missing");
}

#[test]
fn repl_loop_handles_trap_exit_interrupt_and_signal_dispatch() {
    // 1. Flow::Exit from run_pending_traps breaks out of the REPL, sets status,
    //    and persists history.
    let tmp = TempDir::new("repl-trap-exit");
    let hist_file = tmp.join(".sh_history");
    let mut shell = make_test_shell();
    let _ = shell.vars.set("HISTFILE", hist_file.clone());
    shell.history.push("echo before_trap".into()).unwrap();

    let mut read_calls = 0usize;
    let code = run_repl_loop(
        &mut shell,
        |_sh| {
            read_calls += 1;
            ReadOutcome::Eof
        },
        |_sh| Err(Flow::Exit(42)),
        |_sh, _sig| Ok(()),
    );
    assert_eq!(code, 42);
    assert_eq!(shell.status, 42);
    assert_eq!(read_calls, 0, "REPL should exit before reading next line");
    let saved = fs::read_to_string(&hist_file).unwrap();
    assert!(saved.contains("echo before_trap"));

    // 2. Flow::Interrupt from run_pending_traps sets status 130 and keeps the
    //    REPL running until EOF.
    let mut shell2 = make_test_shell();
    let _ = shell2.vars.set("HISTFILE", tmp.join("hist2"));
    let mut trap_calls = 0usize;
    let code2 = run_repl_loop(
        &mut shell2,
        |_sh| ReadOutcome::Eof,
        |_sh| {
            trap_calls += 1;
            if trap_calls == 1 {
                Err(Flow::Interrupt)
            } else {
                Ok(())
            }
        },
        |_sh, _sig| Ok(()),
    );
    assert_eq!(code2, 130);
    assert_eq!(shell2.status, 130);

    // 3. ReadOutcome::Signal(SIGUSR1) dispatches the signal trap and honors
    //    Flow::Exit returned by the trap.
    let mut shell3 = make_test_shell();
    let hist3 = tmp.join("hist3");
    let _ = shell3.vars.set("HISTFILE", hist3.clone());
    shell3.history.push("echo saved_on_usr1".into()).unwrap();
    let mut seen_sigs = Vec::new();
    let mut outcomes = vec![ReadOutcome::Eof, ReadOutcome::Signal(signal::SIGUSR1)];
    let code3 = run_repl_loop(
        &mut shell3,
        |_sh| outcomes.pop().unwrap_or(ReadOutcome::Eof),
        |_sh| Ok(()),
        |_sh, sig| {
            seen_sigs.push(sig);
            Err(Flow::Exit(17))
        },
    );
    assert_eq!(seen_sigs, vec![signal::SIGUSR1]);
    assert_eq!(code3, 17);
    assert_eq!(shell3.status, 17);
    assert!(
        fs::read_to_string(&hist3)
            .unwrap()
            .contains("echo saved_on_usr1")
    );

    // 4. Both ReadOutcome::Signal(SIGINT) and ReadOutcome::Interrupted set
    //    status 130 and invoke signal dispatch so installed INT traps execute.
    let mut shell4 = make_test_shell();
    let _ = shell4.vars.set("HISTFILE", tmp.join("hist4"));
    let mut int_sigs = Vec::new();
    let mut int_statuses = Vec::new();
    let mut outcomes4 = vec![
        ReadOutcome::Eof,
        ReadOutcome::Interrupted,
        ReadOutcome::Signal(signal::SIGINT),
    ];
    let code4 = run_repl_loop(
        &mut shell4,
        |_sh| outcomes4.pop().unwrap_or(ReadOutcome::Eof),
        |_sh| Ok(()),
        |sh, sig| {
            int_sigs.push(sig);
            int_statuses.push(sh.status);
            if int_sigs.len() == 2 {
                Err(Flow::Exit(19))
            } else {
                Ok(())
            }
        },
    );
    assert_eq!(int_sigs, vec![signal::SIGINT, signal::SIGINT]);
    assert_eq!(int_statuses, vec![130, 130]);
    assert_eq!(code4, 19);
    assert_eq!(shell4.status, 19);
}

#[test]
fn comment_trailing_backslash_does_not_trigger_ps2() {
    let aliases = BTreeMap::new();
    assert!(!editor::command_needs_more_lines("# comment \\", &aliases));
    assert!(!editor::command_needs_more_lines(
        "echo ok # comment \\",
        &aliases
    ));
    assert!(!editor::command_needs_more_lines(
        "echo ok;# comment \\",
        &aliases
    ));
    assert!(editor::command_needs_more_lines(
        "echo foo#bar \\",
        &aliases
    ));
    assert!(editor::command_needs_more_lines(
        "echo \"# not comment\" \\",
        &aliases
    ));
    assert!(editor::command_needs_more_lines(
        "echo '# not comment' \\",
        &aliases
    ));
    assert!(editor::command_needs_more_lines("echo \\# \\", &aliases));
    assert!(editor::command_needs_more_lines(
        "# first comment \\\necho next \\",
        &aliases
    ));

    let mut shell = make_test_shell();
    let (outcome, _out) = run_pty_session(
        &mut shell,
        (24, 80),
        vec![MasterAction::Send(b"# comment \\\r".to_vec())],
    );
    assert_eq!(outcome, ReadOutcome::Line("# comment \\".into()));
}

struct CwdRestore {
    orig: String,
}

impl Drop for CwdRestore {
    fn drop(&mut self) {
        let _ = env::set_current_dir(&self.orig);
    }
}

#[test]
fn empty_path_does_not_resolve_cwd_for_highlight_or_completion() {
    let tmp = TempDir::new("empty-path");
    let tool = tmp.join("local_cwd_tool");
    fs::write(&tool, "#!/bin/sh\n").unwrap();
    fs::set_permissions(&tool, fs::Permissions::from_mode(0o755)).unwrap();

    let orig = env::current_dir().unwrap();
    let _restore = CwdRestore { orig };
    env::set_current_dir(&tmp.path).unwrap();

    let mut shell = make_test_shell();
    let _ = shell.vars.set("PATH", String::new());

    assert!(
        !highlight::command_exists(&shell, "local_cwd_tool"),
        "empty PATH must not resolve executables from cwd"
    );
    let colored = highlight::highlight(&shell, "local_cwd_tool");
    assert!(colored.contains(highlight::COLOR_ERROR));

    let comp = complete::complete(&shell, "local_cwd_", 10);
    assert!(
        comp.candidates.is_empty(),
        "empty PATH must not complete executables from cwd"
    );

    // Explicit relative path still works, and explicit PATH still resolves it.
    assert!(highlight::command_exists(&shell, "./local_cwd_tool"));
    let _ = shell.vars.set("PATH", tmp.path.clone());
    assert!(highlight::command_exists(&shell, "local_cwd_tool"));
}
