//! Builtin command registry and dispatch.
//!
//! Owned by Track 6. Track 5 dispatches builtins through [`dispatch`] and
//! [`dispatch_declaration`], and Track 7 queries [`names`] and
//! [`options_for`] for completion and syntax highlighting.

mod control;
mod io;
mod jobs;
mod lookup;
mod misc;
mod nav;
mod test_cmd;
mod vars;

#[cfg(test)]
mod tests;

use fe_ulib::prelude::*;
use fe_ulib::signal;

use crate::ast::Arg;
use crate::os;
use crate::shell::{Exec, Shell};
use crate::trap::TRAP_EXIT;

/// All builtin command names recognized by the shell.
pub const BUILTINS: &[&str] = &[
    ".", ":", "[", "alias", "bg", "break", "cd", "command", "continue", "declare", "echo", "eval",
    "exec", "exit", "export", "false", "fg", "getopts", "help", "history", "jobs", "kill", "let",
    "local", "printf", "pwd", "read", "readonly", "return", "set", "shift", "shopt", "source",
    "test", "times", "trap", "true", "type", "typeset", "umask", "unalias", "unset", "wait",
    "which",
];

/// POSIX special builtins whose assignment errors abort non-interactive shells.
pub const SPECIAL_BUILTINS: &[&str] = &[
    ".", ":", "break", "continue", "eval", "exec", "exit", "export", "readonly", "return", "set",
    "shift", "times", "trap", "unset",
];

/// Declaration builtins that accept parsed `Arg::Assign` entries directly.
pub const DECLARATION_BUILTINS: &[&str] = &["declare", "export", "local", "readonly", "typeset"];

/// All builtin names in sorted order.
pub fn names() -> &'static [&'static str] {
    BUILTINS
}

/// True if `name` is a shell builtin.
pub fn is_builtin(name: &str) -> bool {
    BUILTINS.binary_search(&name).is_ok()
}

/// True if `name` is a POSIX special builtin.
pub fn is_special(name: &str) -> bool {
    SPECIAL_BUILTINS.binary_search(&name).is_ok()
}

/// True if `name` accepts raw parsed assignment arguments (`Arg::Assign`).
pub fn is_declaration(name: &str) -> bool {
    DECLARATION_BUILTINS.binary_search(&name).is_ok()
}

/// Known option flags for `name`, used by interactive completion.
pub fn options_for(name: &str) -> &'static [&'static str] {
    match name {
        "alias" => &["-p"],
        "cd" | "pwd" => &["-L", "-P"],
        "command" => &["-p", "-v", "-V"],
        "declare" | "typeset" => &["-a", "-f", "-F", "-g", "-p", "-r", "-x", "+x"],
        "echo" => &["-n", "-e", "-E"],
        "export" => &["-f", "-n", "-p"],
        "help" => &["-s"],
        "history" => &["-a", "-c", "-d", "-r", "-w"],
        "jobs" => &["-l", "-p", "-r", "-s"],
        "kill" => &["-l", "-n", "-s"],
        "local" => &["-a", "-p", "-r", "-x", "+x"],
        "printf" => &["-v"],
        "read" => &["-a", "-d", "-e", "-n", "-N", "-p", "-r", "-s", "-u"],
        "readonly" => &["-a", "-f", "-p"],
        "set" => &[
            "-a", "-b", "-C", "-e", "-f", "-m", "-n", "-o", "-u", "-v", "-x", "+a", "+b", "+C",
            "+e", "+f", "+m", "+n", "+o", "+u", "+v", "+x",
        ],
        "shopt" => &["-o", "-p", "-q", "-s", "-u"],
        "trap" => &["-l", "-p"],
        "type" => &["-a", "-f", "-p", "-P", "-t"],
        "umask" => &["-p", "-S"],
        "unalias" => &["-a"],
        "unset" => &["-f", "-n", "-v"],
        "which" => &["-a"],
        _ => &[],
    }
}

/// Dispatch an ordinary builtin command with expanded arguments.
///
/// Returns `None` if `name` is not a builtin.
pub fn dispatch(shell: &mut Shell, name: &str, args: &[String]) -> Option<Exec<i32>> {
    if !is_builtin(name) {
        return None;
    }
    Some(match name {
        "." | "source" => control::source(shell, name, args),
        ":" | "true" => test_cmd::always_true(),
        "[" | "test" => test_cmd::test(shell, name, args),
        "alias" => lookup::alias(shell, args),
        "bg" => jobs::bg(shell, args),
        "break" => control::break_cmd(shell, args),
        "cd" => nav::cd(shell, args),
        "command" => lookup::command(shell, args),
        "continue" => control::continue_cmd(shell, args),
        "declare" | "export" | "local" | "readonly" | "typeset" => {
            vars::dispatch_declaration_words(shell, name, args)
        }
        "echo" => io::echo(shell, args),
        "eval" => control::eval(shell, args),
        "exec" => control::exec(shell, args),
        "exit" => control::exit(shell, args),
        "false" => test_cmd::always_false(),
        "fg" => jobs::fg(shell, args),
        "getopts" => vars::getopts(shell, args),
        "help" => misc::help(shell, args),
        "history" => misc::history(shell, args),
        "jobs" => jobs::jobs(shell, args),
        "kill" => jobs::kill(shell, args),
        "let" => vars::let_cmd(shell, args),
        "printf" => io::printf(shell, args),
        "pwd" => nav::pwd(shell, args),
        "read" => io::read(shell, args),
        "return" => control::return_cmd(shell, args),
        "set" => vars::set(shell, args),
        "shift" => vars::shift(shell, args),
        "shopt" => vars::shopt(shell, args),
        "times" => misc::times(shell, args),
        "trap" => control::trap(shell, args),
        "type" => lookup::type_cmd(shell, args),
        "umask" => misc::umask(shell, args),
        "unalias" => lookup::unalias(shell, args),
        "unset" => vars::unset(shell, args),
        "wait" => jobs::wait(shell, args),
        "which" => lookup::which(shell, args),
        _ => return None,
    })
}

/// Dispatch a declaration builtin (`export`, `readonly`, `local`, `declare`,
/// `typeset`) with raw parsed arguments so array assignments stay intact.
///
/// Returns `None` if `name` is not a declaration builtin.
pub fn dispatch_declaration(shell: &mut Shell, name: &str, args: &[Arg]) -> Option<Exec<i32>> {
    vars::dispatch_declaration(shell, name, args)
}

// Shared helpers for builtin submodules.

#[cfg(test)]
pub(super) static TEST_STDOUT: fe_ulib::sync::Mutex<Option<Vec<u8>>> =
    fe_ulib::sync::Mutex::new(None);

/// Write raw bytes to standard output, reporting write failures via `shell.error`.
pub(super) fn write_out(shell: &Shell, name: &str, bytes: &[u8]) -> Result<(), i32> {
    #[cfg(test)]
    if let Ok(mut guard) = TEST_STDOUT.lock()
        && let Some(buf) = guard.as_mut()
    {
        buf.extend_from_slice(bytes);
        return Ok(());
    }
    os::write_all(1, bytes).map_err(|e| {
        shell.error(&format!("{name}: write error: {e}"));
        1
    })
}

/// Write a line followed by `\n` to standard output.
pub(super) fn write_line(shell: &Shell, name: &str, line: &str) -> Result<(), i32> {
    let mut buf = String::with_capacity(line.len() + 1);
    buf.push_str(line);
    buf.push('\n');
    write_out(shell, name, buf.as_bytes())
}

/// Single-quote a string so it parses back literally in POSIX shell syntax.
pub(super) fn single_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for ch in s.chars() {
        if ch == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

/// Parse a signed base-10 integer, trimming leading and trailing ASCII whitespace.
pub(super) fn parse_i64(s: &str) -> Option<i64> {
    s.trim().parse::<i64>().ok()
}

/// Known POSIX signal table supported by `fe-abi`.
const SIGNALS: &[(i32, &str)] = &[
    (signal::SIGHUP, "HUP"),
    (signal::SIGINT, "INT"),
    (signal::SIGQUIT, "QUIT"),
    (signal::SIGILL, "ILL"),
    (signal::SIGABRT, "ABRT"),
    (signal::SIGBUS, "BUS"),
    (signal::SIGFPE, "FPE"),
    (signal::SIGKILL, "KILL"),
    (signal::SIGUSR1, "USR1"),
    (signal::SIGSEGV, "SEGV"),
    (signal::SIGUSR2, "USR2"),
    (signal::SIGPIPE, "PIPE"),
    (signal::SIGALRM, "ALRM"),
    (signal::SIGTERM, "TERM"),
    (signal::SIGCHLD, "CHLD"),
    (signal::SIGCONT, "CONT"),
    (signal::SIGSTOP, "STOP"),
    (signal::SIGTSTP, "TSTP"),
    (signal::SIGTTIN, "TTIN"),
    (signal::SIGTTOU, "TTOU"),
    (signal::SIGWINCH, "WINCH"),
];

pub(super) fn all_signals() -> &'static [(i32, &'static str)] {
    SIGNALS
}

/// Canonical signal name without the `SIG` prefix (`EXIT` for `0`).
pub(super) fn signal_name_for(sig: i32) -> Option<&'static str> {
    if sig == TRAP_EXIT {
        return Some("EXIT");
    }
    SIGNALS
        .iter()
        .find_map(|&(num, name)| (num == sig).then_some(name))
}

/// Parse a signal specification (`EXIT`, `0`, `INT`, `SIGINT`, `15`, etc.).
pub(super) fn parse_signal_spec(spec: &str, allow_zero: bool) -> Option<i32> {
    if let Some(num) = parse_i64(spec) {
        if num == 0 {
            return allow_zero.then_some(TRAP_EXIT);
        }
        let sig = i32::try_from(num).ok()?;
        return signal_name_for(sig).map(|_| sig);
    }
    let upper = spec.to_ascii_uppercase();
    let bare = upper.strip_prefix("SIG").unwrap_or(&upper);
    if bare == "EXIT" {
        return allow_zero.then_some(TRAP_EXIT);
    }
    SIGNALS
        .iter()
        .find_map(|&(num, name)| (name == bare).then_some(num))
}
