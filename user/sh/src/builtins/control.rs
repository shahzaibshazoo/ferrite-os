//! Execution and control-flow builtins:
//! `eval`, `source`, `.`, `exec`, `exit`, `return`, `break`, `continue`, and `trap`.

use fe_ulib::prelude::*;
use fe_ulib::{fs, path};

use crate::os;
use crate::shell::{Exec, Flow, MAX_CALL_DEPTH, Shell};
use crate::trap::{TRAP_EXIT, TrapAction, Traps};

use super::{all_signals, parse_i64, parse_signal_spec, signal_name_for, single_quote, write_line};

/// `eval [arg ...]`
pub fn eval(shell: &mut Shell, args: &[String]) -> Exec<i32> {
    let rest = if args.first().map(String::as_str) == Some("--") {
        &args[1..]
    } else {
        args
    };
    let joined = rest.join(" ");
    if joined.trim().is_empty() {
        return Ok(0);
    }
    shell.run_source(&joined, None)
}

/// Locate a script file for `source` / `.`: direct path if it contains `/`,
/// otherwise search `PATH` and fall back to the current directory.
fn locate_source_file(shell: &Shell, filename: &str) -> Option<String> {
    if filename.contains('/') {
        return Some(filename.to_string());
    }
    if let Some(path_var) = shell.vars.value("PATH") {
        for dir in path_var.split(':') {
            let dir = if dir.is_empty() { "." } else { dir };
            let candidate = path::join(dir, filename);
            if fs::metadata(&candidate).is_ok_and(|m| m.is_file()) {
                return Some(candidate);
            }
        }
    }
    if fs::metadata(filename).is_ok_and(|m| m.is_file()) {
        return Some(filename.to_string());
    }
    None
}

/// `source filename [arguments ...]` and `. filename [arguments ...]`
pub fn source(shell: &mut Shell, name: &str, args: &[String]) -> Exec<i32> {
    let rest = if args.first().map(String::as_str) == Some("--") {
        &args[1..]
    } else {
        args
    };
    let Some(filename) = rest.first() else {
        shell.error(&format!("{name}: filename argument required"));
        return Ok(2);
    };

    let Some(resolved) = locate_source_file(shell, filename) else {
        shell.error(&format!("{name}: {filename}: file not found"));
        return Ok(1);
    };

    let contents = match fs::read_to_string(&resolved) {
        Ok(text) => text,
        Err(e) => {
            shell.error(&format!("{name}: {resolved}: {e}"));
            return Ok(1);
        }
    };

    if shell.source_depth >= MAX_CALL_DEPTH {
        return Err(shell.fatal(&format!("{name}: maximum nesting depth exceeded"), 1));
    }

    let extra_args = &rest[1..];
    let saved_params = if !extra_args.is_empty() {
        Some(core::mem::replace(&mut shell.params, extra_args.to_vec()))
    } else {
        None
    };
    let saved_script = shell.script.replace(resolved.clone());
    let saved_line = core::mem::replace(&mut shell.line, 1);
    shell.source_depth += 1;

    let result = shell.run_source(&contents, Some(&resolved));

    shell.source_depth -= 1;
    shell.script = saved_script;
    shell.line = saved_line;
    if let Some(params) = saved_params {
        shell.params = params;
    }

    match result {
        Err(Flow::Return(code)) => Ok(code),
        other => other,
    }
}

/// Strip a single leading `--` option terminator for `exec`.
pub(super) fn exec_args(args: &[String]) -> &[String] {
    if args.first().map(String::as_str) == Some("--") {
        &args[1..]
    } else {
        args
    }
}

/// `exec [command [arguments ...]]`
pub fn exec(shell: &mut Shell, args: &[String]) -> Exec<i32> {
    shell.exec_replace(exec_args(args))
}

/// `exit [n]`
pub fn exit(shell: &mut Shell, args: &[String]) -> Exec<i32> {
    if args.len() > 1 {
        shell.error("exit: too many arguments");
        return Ok(1);
    }
    let code = match args.first() {
        None => shell.status & 0xff,
        Some(arg) => match parse_i64(arg) {
            Some(n) => (n & 0xff) as i32,
            None => {
                shell.error(&format!("exit: {arg}: numeric argument required"));
                return Err(Flow::Exit(2));
            }
        },
    };
    if shell.interactive() && shell.jobs.has_stopped() && !shell.warned_stopped {
        shell.warned_stopped = true;
        os::warn("There are stopped jobs.");
        return Ok(1);
    }
    Err(Flow::Exit(code))
}

/// `return [n]`
pub fn return_cmd(shell: &mut Shell, args: &[String]) -> Exec<i32> {
    if args.len() > 1 {
        shell.error("return: too many arguments");
        return Ok(1);
    }
    let code = match args.first() {
        None => shell.status & 0xff,
        Some(arg) => match parse_i64(arg) {
            Some(n) => (n & 0xff) as i32,
            None => {
                shell.error(&format!("return: {arg}: numeric argument required"));
                return Err(Flow::Return(2));
            }
        },
    };
    Err(Flow::Return(code))
}

fn parse_loop_count(shell: &Shell, name: &str, args: &[String]) -> Result<u32, i32> {
    if args.len() > 1 {
        shell.error(&format!("{name}: too many arguments"));
        return Err(1);
    }
    match args.first() {
        None => Ok(1),
        Some(arg) => match parse_i64(arg) {
            Some(n) if n >= 1 => Ok(n.min(u32::MAX as i64) as u32),
            Some(_) => {
                shell.error(&format!("{name}: {arg}: loop count out of range"));
                Err(1)
            }
            None => {
                shell.error(&format!("{name}: {arg}: numeric argument required"));
                Err(2)
            }
        },
    }
}

/// `break [n]`
pub fn break_cmd(shell: &mut Shell, args: &[String]) -> Exec<i32> {
    let n = match parse_loop_count(shell, "break", args) {
        Ok(n) => n,
        Err(code) => return Ok(code),
    };
    if shell.loop_depth == 0 {
        shell.error("break: only meaningful in a `for', `while', or `until' loop");
        return Ok(0);
    }
    Err(Flow::Break(n.min(shell.loop_depth)))
}

/// `continue [n]`
pub fn continue_cmd(shell: &mut Shell, args: &[String]) -> Exec<i32> {
    let n = match parse_loop_count(shell, "continue", args) {
        Ok(n) => n,
        Err(code) => return Ok(code),
    };
    if shell.loop_depth == 0 {
        shell.error("continue: only meaningful in a `for', `while', or `until' loop");
        return Ok(0);
    }
    Err(Flow::Continue(n.min(shell.loop_depth)))
}

fn format_trap_line(sig: i32, action: &TrapAction) -> String {
    let name = signal_name_for(sig).unwrap_or("UNKNOWN");
    let cmd = match action {
        TrapAction::Ignore => String::from("''"),
        TrapAction::Run(text) => single_quote(text),
    };
    format!("trap -- {cmd} {name}")
}

fn resolve_trap_signal(spec: &str) -> Option<i32> {
    Traps::parse_signal(spec).or_else(|| parse_signal_spec(spec, true))
}

/// `trap [-lp] [[arg] signal_spec ...]`
pub fn trap(shell: &mut Shell, args: &[String]) -> Exec<i32> {
    let mut list_signals = false;
    let mut print_traps = false;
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
                'l' => list_signals = true,
                'p' => print_traps = true,
                _ => {
                    shell.error(&format!("trap: -{ch}: invalid option"));
                    return Ok(2);
                }
            }
        }
        idx += 1;
    }

    if list_signals {
        let mut line = String::new();
        for (i, &(num, name)) in all_signals().iter().enumerate() {
            if i > 0 {
                line.push(' ');
            }
            line.push_str(&format!("{num}) SIG{name}"));
        }
        if write_line(shell, "trap", &line).is_err() {
            return Ok(1);
        }
        return Ok(0);
    }

    let rest = &args[idx..];
    if rest.is_empty() || print_traps {
        if rest.is_empty() {
            let lines: Vec<String> = shell
                .traps
                .iter()
                .map(|(sig, action)| format_trap_line(sig, action))
                .collect();
            for line in lines {
                if write_line(shell, "trap", &line).is_err() {
                    return Ok(1);
                }
            }
            return Ok(0);
        }
        let mut status = 0;
        for spec in rest {
            let Some(sig) = resolve_trap_signal(spec) else {
                shell.error(&format!("trap: {spec}: invalid signal specification"));
                status = 1;
                continue;
            };
            if let Some(action) = shell.traps.get(sig) {
                let line = format_trap_line(sig, action);
                if write_line(shell, "trap", &line).is_err() {
                    return Ok(1);
                }
            }
        }
        return Ok(status);
    }

    let first = &rest[0];
    let first_is_unsigned = !first.is_empty() && first.chars().all(|c| c.is_ascii_digit());

    let (action, specs): (Option<TrapAction>, &[String]) = if rest.len() == 1 {
        // Single argument resets that signal to its default disposition.
        (None, rest)
    } else if first == "-" {
        (None, &rest[1..])
    } else if first_is_unsigned {
        // POSIX: an unsigned decimal first operand resets every listed signal.
        (None, rest)
    } else if first.is_empty() {
        (Some(TrapAction::Ignore), &rest[1..])
    } else {
        (Some(TrapAction::Run(first.clone())), &rest[1..])
    };

    let mut parsed_sigs = Vec::with_capacity(specs.len());
    for spec in specs {
        let Some(sig) = resolve_trap_signal(spec) else {
            shell.error(&format!("trap: {spec}: invalid signal specification"));
            return Ok(1);
        };
        if sig == TRAP_EXIT || signal_name_for(sig).is_some() {
            parsed_sigs.push(sig);
        } else {
            shell.error(&format!("trap: {spec}: invalid signal specification"));
            return Ok(1);
        }
    }

    for sig in parsed_sigs {
        shell.set_trap(sig, action.clone())?;
    }
    Ok(0)
}
