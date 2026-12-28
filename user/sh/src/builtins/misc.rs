//! System and interactive helper builtins: `umask`, `times`, `history`, and `help`.

use core::time::Duration;
use fe_ulib::fs::OpenOptions;
use fe_ulib::io::Write;
use fe_ulib::prelude::*;
use fe_ulib::time;

use crate::interactive::history::History;
use crate::shell::{Exec, Shell};

use super::{parse_i64, write_line};

// `umask`

/// Parse an octal mask (`0`..=`0o777`).
pub(super) fn parse_octal_umask(spec: &str) -> Option<u32> {
    if spec.is_empty() || spec.len() > 4 || !spec.bytes().all(|b| (b'0'..=b'7').contains(&b)) {
        return None;
    }
    let val = u32::from_str_radix(spec, 8).ok()?;
    (val <= 0o777).then_some(val)
}

/// Apply a POSIX symbolic mode string (`u=rwx,g=rx,o=rx`) to an existing umask.
pub(super) fn apply_symbolic_umask(current_mask: u32, spec: &str) -> Option<u32> {
    if spec.is_empty() {
        return None;
    }
    // Symbolic mode operates on the allowed permission bits (`!mask & 0o777`).
    let mut perms = (!current_mask) & 0o777;
    for clause in spec.split(',') {
        if clause.is_empty() {
            return None;
        }
        let bytes = clause.as_bytes();
        let mut i = 0;
        let mut who: u32 = 0;
        while i < bytes.len() {
            match bytes[i] {
                b'u' => who |= 0o700,
                b'g' => who |= 0o070,
                b'o' => who |= 0o007,
                b'a' => who |= 0o777,
                _ => break,
            }
            i += 1;
        }
        if who == 0 {
            who = 0o777;
        }
        if i >= bytes.len() {
            return None;
        }
        while i < bytes.len() {
            let op = bytes[i];
            if !matches!(op, b'+' | b'-' | b'=') {
                return None;
            }
            i += 1;
            let mut bits: u32 = 0;
            while i < bytes.len() && !matches!(bytes[i], b'+' | b'-' | b'=') {
                match bytes[i] {
                    b'r' => bits |= 0o444,
                    b'w' => bits |= 0o222,
                    b'x' => bits |= 0o111,
                    b'X' => {
                        if perms & 0o111 != 0 {
                            bits |= 0o111;
                        }
                    }
                    b'u' => {
                        let u = (perms >> 6) & 0o7;
                        bits |= (u << 6) | (u << 3) | u;
                    }
                    b'g' => {
                        let g = (perms >> 3) & 0o7;
                        bits |= (g << 6) | (g << 3) | g;
                    }
                    b'o' => {
                        let o = perms & 0o7;
                        bits |= (o << 6) | (o << 3) | o;
                    }
                    _ => return None,
                }
                i += 1;
            }
            let masked = bits & who;
            match op {
                b'+' => perms |= masked,
                b'-' => perms &= !masked,
                b'=' => perms = (perms & !who) | masked,
                _ => return None,
            }
        }
    }
    Some((!perms) & 0o777)
}

/// Format a umask value in POSIX `-S` symbolic notation (`u=rwx,g=rx,o=rx`).
#[cfg(test)]
pub(super) fn format_symbolic_umask(mask: u32) -> String {
    let perms = (!mask) & 0o777;
    let triplet = |shift: u32| -> String {
        let mut s = String::new();
        let bits = (perms >> shift) & 0o7;
        if bits & 4 != 0 {
            s.push('r');
        }
        if bits & 2 != 0 {
            s.push('w');
        }
        if bits & 1 != 0 {
            s.push('x');
        }
        s
    };
    format!("u={},g={},o={}", triplet(6), triplet(3), triplet(0))
}

/// `umask [-p] [-S] [mode]`
///
/// Validates flags and mode syntax, then reports that the operating system ABI
/// does not expose a `umask` system call yet.
pub fn umask(shell: &mut Shell, args: &[String]) -> Exec<i32> {
    let mut idx = 0;
    while idx < args.len() {
        let arg = &args[idx];
        if arg == "--" {
            idx += 1;
            break;
        }
        if !arg.starts_with('-') || arg == "-" {
            break;
        }
        for ch in arg[1..].chars() {
            match ch {
                'S' | 'p' => {}
                _ => {
                    shell.error(&format!("umask: -{ch}: invalid option"));
                    return Ok(2);
                }
            }
        }
        idx += 1;
    }

    let rest = &args[idx..];
    if rest.len() > 1 {
        shell.error("umask: too many arguments");
        return Ok(1);
    }

    if let Some(mode) = rest.first() {
        let valid =
            parse_octal_umask(mode).is_some() || apply_symbolic_umask(0o022, mode).is_some();
        if !valid {
            shell.error(&format!(
                "umask: {mode}: invalid symbolic mode or octal number"
            ));
            return Ok(1);
        }
    }

    shell.error("umask: not supported by the operating system");
    Ok(1)
}

// `times`

fn format_posix_duration(d: Duration) -> String {
    let total_ms = d.as_millis();
    let mins = total_ms / 60_000;
    let rem_ms = total_ms % 60_000;
    let secs = rem_ms / 1_000;
    let ms = rem_ms % 1_000;
    format!("{mins}m{secs}.{ms:03}s")
}

/// `times`
pub fn times(shell: &mut Shell, args: &[String]) -> Exec<i32> {
    for arg in args {
        if arg == "--" {
            break;
        }
        if arg.starts_with('-') && arg.len() > 1 {
            shell.error(&format!("times: {arg}: invalid option"));
            return Ok(2);
        }
    }
    let cpu = format_posix_duration(time::process_cpu_time());
    let zero = "0m0.000s";
    let line1 = format!("{cpu} {zero}");
    let line2 = format!("{zero} {zero}");
    if write_line(shell, "times", &line1).is_err() || write_line(shell, "times", &line2).is_err() {
        return Ok(1);
    }
    Ok(0)
}

// `history`

fn default_history_file(shell: &Shell) -> String {
    if let Some(file) = shell.vars.value("HISTFILE")
        && !file.is_empty()
    {
        return file.to_string();
    }
    let home = shell.home();
    if home.ends_with('/') {
        format!("{home}.sh_history")
    } else {
        format!("{home}/.sh_history")
    }
}

/// `history [-c] [-d offset] [-r [file]] [-w [file]] [-a [file]] [n]`
pub fn history(shell: &mut Shell, args: &[String]) -> Exec<i32> {
    if args.is_empty() {
        return print_history(shell, None);
    }

    let mut idx = 0;
    if args[0] == "--" {
        idx = 1;
    }

    if idx < args.len() && args[idx].starts_with('-') && args[idx].len() > 1 {
        let flag = args[idx].as_str();
        match flag {
            "-c" => {
                shell.history.clear();
                return Ok(0);
            }
            "-d" => {
                let Some(offset_str) = args.get(idx + 1) else {
                    shell.error("history: -d: option requires an argument");
                    return Ok(2);
                };
                return delete_history_entry(shell, offset_str);
            }
            s if s.starts_with("-d") => {
                return delete_history_entry(shell, &s[2..]);
            }
            "-r" => {
                let path = args
                    .get(idx + 1)
                    .cloned()
                    .unwrap_or_else(|| default_history_file(shell));
                if let Err(msg) = shell.history.load(&path) {
                    shell.error(&format!("history: {path}: {msg}"));
                    return Ok(1);
                }
                return Ok(0);
            }
            "-w" => {
                let path = args
                    .get(idx + 1)
                    .cloned()
                    .unwrap_or_else(|| default_history_file(shell));
                if let Err(msg) = shell.history.save(&path) {
                    shell.error(&format!("history: {path}: {msg}"));
                    return Ok(1);
                }
                return Ok(0);
            }
            "-a" => {
                let path = args
                    .get(idx + 1)
                    .cloned()
                    .unwrap_or_else(|| default_history_file(shell));
                return append_history(shell, &path);
            }
            other => {
                shell.error(&format!("history: {other}: invalid option"));
                return Ok(2);
            }
        }
    }

    let rest = &args[idx..];
    if rest.is_empty() {
        return print_history(shell, None);
    }
    if rest.len() > 1 {
        shell.error("history: too many arguments");
        return Ok(1);
    }
    let Some(count) = parse_i64(&rest[0]).filter(|&n| n >= 0) else {
        shell.error(&format!("history: {}: numeric argument required", rest[0]));
        return Ok(2);
    };
    print_history(shell, Some(count as usize))
}

fn print_history(shell: &Shell, count: Option<usize>) -> Exec<i32> {
    let entries = shell.history.entries();
    let start = match count {
        Some(n) => entries.len().saturating_sub(n),
        None => 0,
    };
    for (i, entry) in entries.iter().enumerate().skip(start) {
        let line = format!("{:>5}  {entry}", i + 1);
        if write_line(shell, "history", &line).is_err() {
            return Ok(1);
        }
    }
    Ok(0)
}

fn delete_history_entry(shell: &mut Shell, offset_str: &str) -> Exec<i32> {
    let Some(offset) = parse_i64(offset_str) else {
        shell.error(&format!("history: {offset_str}: numeric argument required"));
        return Ok(2);
    };
    let len = shell.history.len();
    let target = if offset > 0 {
        (offset - 1) as usize
    } else if offset < 0 {
        let pos = len as i64 + offset;
        if pos < 0 {
            shell.error(&format!(
                "history: {offset_str}: history position out of range"
            ));
            return Ok(1);
        }
        pos as usize
    } else {
        shell.error(&format!(
            "history: {offset_str}: history position out of range"
        ));
        return Ok(1);
    };
    if target >= len {
        shell.error(&format!(
            "history: {offset_str}: history position out of range"
        ));
        return Ok(1);
    }

    let mut rebuilt = History::new(shell.history.max_entries());
    for (i, entry) in shell.history.entries().iter().enumerate() {
        if i == target {
            continue;
        }
        if let Err(msg) = rebuilt.push(entry.clone()) {
            shell.error(&format!("history: {msg}"));
            return Ok(1);
        }
    }
    shell.history = rebuilt;
    Ok(0)
}

fn append_history(shell: &Shell, path: &str) -> Exec<i32> {
    let mut file = match OpenOptions::new()
        .write(true)
        .create(true)
        .append(true)
        .mode(0o600)
        .open(path)
    {
        Ok(f) => f,
        Err(e) => {
            shell.error(&format!("history: {path}: {e}"));
            return Ok(1);
        }
    };
    for entry in shell.history.entries() {
        if let Err(e) = file
            .write_all(entry.as_bytes())
            .and_then(|()| file.write_all(b"\n"))
        {
            shell.error(&format!("history: {path}: {e}"));
            return Ok(1);
        }
    }
    Ok(0)
}

// `help`

struct HelpEntry {
    name: &'static str,
    usage: &'static str,
    summary: &'static str,
}

const HELP_ENTRIES: &[HelpEntry] = &[
    HelpEntry {
        name: ".",
        usage: ". filename [arguments ...]",
        summary: "Read and execute commands from a file in the current shell.",
    },
    HelpEntry {
        name: ":",
        usage: ": [arguments ...]",
        summary: "Do nothing and return exit status 0.",
    },
    HelpEntry {
        name: "[",
        usage: "[ expr ]",
        summary: "Evaluate a conditional expression.",
    },
    HelpEntry {
        name: "alias",
        usage: "alias [-p] [name[=value] ...]",
        summary: "Define or display command aliases.",
    },
    HelpEntry {
        name: "bg",
        usage: "bg [jobspec ...]",
        summary: "Resume stopped jobs in the background.",
    },
    HelpEntry {
        name: "break",
        usage: "break [n]",
        summary: "Exit from enclosing for, while, or until loops.",
    },
    HelpEntry {
        name: "cd",
        usage: "cd [-L | -P] [dir]",
        summary: "Change the shell working directory.",
    },
    HelpEntry {
        name: "command",
        usage: "command [-pVv] command [arg ...]",
        summary: "Run a command bypassing shell functions, or describe how it resolves.",
    },
    HelpEntry {
        name: "continue",
        usage: "continue [n]",
        summary: "Resume the next iteration of an enclosing loop.",
    },
    HelpEntry {
        name: "declare",
        usage: "declare [-afFgprx] [+x] [name[=value] ...]",
        summary: "Set variable values and attributes, or print declarations.",
    },
    HelpEntry {
        name: "echo",
        usage: "echo [-neE] [arg ...]",
        summary: "Write arguments to standard output.",
    },
    HelpEntry {
        name: "eval",
        usage: "eval [arg ...]",
        summary: "Combine arguments and execute them as a shell command.",
    },
    HelpEntry {
        name: "exec",
        usage: "exec [command [arg ...]]",
        summary: "Replace the shell with a command, or apply redirections permanently.",
    },
    HelpEntry {
        name: "exit",
        usage: "exit [n]",
        summary: "Exit the shell with status n.",
    },
    HelpEntry {
        name: "export",
        usage: "export [-fn] [name[=value] ...] or export -p",
        summary: "Mark variables for export to child processes.",
    },
    HelpEntry {
        name: "false",
        usage: "false",
        summary: "Return an unsuccessful exit status of 1.",
    },
    HelpEntry {
        name: "fg",
        usage: "fg [jobspec]",
        summary: "Move a job to the foreground.",
    },
    HelpEntry {
        name: "getopts",
        usage: "getopts optstring name [arg ...]",
        summary: "Parse short command options from positional parameters.",
    },
    HelpEntry {
        name: "help",
        usage: "help [-s] [name ...]",
        summary: "Display usage information for builtin commands.",
    },
    HelpEntry {
        name: "history",
        usage: "history [-c] [-d offset] [-r|-w|-a [file]] [n]",
        summary: "Display or manipulate the command history list.",
    },
    HelpEntry {
        name: "jobs",
        usage: "jobs [-l | -p] [-r] [-s] [jobspec ...]",
        summary: "Display status of active jobs.",
    },
    HelpEntry {
        name: "kill",
        usage: "kill [-s sig | -n num | -sig] pid | jobspec ... or kill -l [sig]",
        summary: "Send a signal to a process or job, or list signal names.",
    },
    HelpEntry {
        name: "let",
        usage: "let arg [arg ...]",
        summary: "Evaluate arithmetic expressions.",
    },
    HelpEntry {
        name: "local",
        usage: "local [-arxp] [name[=value] ...]",
        summary: "Create variables local to the current shell function.",
    },
    HelpEntry {
        name: "printf",
        usage: "printf [-v var] format [arguments ...]",
        summary: "Format and print data according to a format string.",
    },
    HelpEntry {
        name: "pwd",
        usage: "pwd [-L | -P]",
        summary: "Print the name of the current working directory.",
    },
    HelpEntry {
        name: "read",
        usage: "read [-ers] [-a array] [-d delim] [-n|-N nchars] [-p prompt] [-u fd] [name ...]",
        summary: "Read a line from standard input and split it into variables.",
    },
    HelpEntry {
        name: "readonly",
        usage: "readonly [-af] [name[=value] ...] or readonly -p",
        summary: "Mark variables as read-only.",
    },
    HelpEntry {
        name: "return",
        usage: "return [n]",
        summary: "Return from a shell function or sourced script.",
    },
    HelpEntry {
        name: "set",
        usage: "set [-- | -] [(-|+)abCefmnuvx] [(-|+)o [option]] [arg ...]",
        summary: "Set or unset shell options and positional parameters.",
    },
    HelpEntry {
        name: "shift",
        usage: "shift [n]",
        summary: "Shift positional parameters to the left by n.",
    },
    HelpEntry {
        name: "shopt",
        usage: "shopt [-pqsu] [-o] [optname ...]",
        summary: "Set, unset, or display shell behavior options.",
    },
    HelpEntry {
        name: "source",
        usage: "source filename [arguments ...]",
        summary: "Read and execute commands from a file in the current shell.",
    },
    HelpEntry {
        name: "test",
        usage: "test expr",
        summary: "Evaluate a conditional expression.",
    },
    HelpEntry {
        name: "times",
        usage: "times",
        summary: "Display accumulated process CPU times.",
    },
    HelpEntry {
        name: "trap",
        usage: "trap [-lp] [[arg] signal_spec ...]",
        summary: "Set or display signal handlers for the shell.",
    },
    HelpEntry {
        name: "true",
        usage: "true",
        summary: "Return a successful exit status of 0.",
    },
    HelpEntry {
        name: "type",
        usage: "type [-afptP] name [name ...]",
        summary: "Describe how each command name would be interpreted.",
    },
    HelpEntry {
        name: "typeset",
        usage: "typeset [-afFgprx] [+x] [name[=value] ...]",
        summary: "Synonym for declare.",
    },
    HelpEntry {
        name: "umask",
        usage: "umask [-p] [-S] [mode]",
        summary: "Display or set the file creation mask (requires OS support).",
    },
    HelpEntry {
        name: "unalias",
        usage: "unalias [-a] name [name ...]",
        summary: "Remove command alias definitions.",
    },
    HelpEntry {
        name: "unset",
        usage: "unset [-v | -f | -n] [name ...]",
        summary: "Unset values and attributes of shell variables or functions.",
    },
    HelpEntry {
        name: "wait",
        usage: "wait [id ...]",
        summary: "Wait for background jobs or process IDs to complete.",
    },
    HelpEntry {
        name: "which",
        usage: "which [-a] name [name ...]",
        summary: "Locate executable files in PATH.",
    },
];

/// `help [-s] [name ...]`
pub fn help(shell: &mut Shell, args: &[String]) -> Exec<i32> {
    let mut short_only = false;
    let mut idx = 0;

    while idx < args.len() {
        let arg = &args[idx];
        if arg == "--" {
            idx += 1;
            break;
        }
        if !arg.starts_with('-') || arg == "-" {
            break;
        }
        for ch in arg[1..].chars() {
            match ch {
                's' => short_only = true,
                _ => {
                    shell.error(&format!("help: -{ch}: invalid option"));
                    return Ok(2);
                }
            }
        }
        idx += 1;
    }

    let topics = &args[idx..];
    if topics.is_empty() {
        if write_line(shell, "help", "Ferrite sh builtin commands:").is_err() {
            return Ok(1);
        }
        for entry in HELP_ENTRIES {
            let line = format!("  {:<10} {}", entry.name, entry.usage);
            if write_line(shell, "help", &line).is_err() {
                return Ok(1);
            }
        }
        return Ok(0);
    }

    let mut status = 0;
    for topic in topics {
        if let Some(entry) = HELP_ENTRIES.iter().find(|e| e.name == topic) {
            let header = format!("{}: {}", entry.name, entry.usage);
            if write_line(shell, "help", &header).is_err() {
                return Ok(1);
            }
            if !short_only {
                let body = format!("    {}", entry.summary);
                if write_line(shell, "help", &body).is_err() {
                    return Ok(1);
                }
            }
        } else {
            shell.error(&format!("help: no help topics match `{topic}'"));
            status = 1;
        }
    }
    Ok(status)
}
