//! The Ferrite command shell library.
//!
//! This crate exposes the shared shell state, parser, expander, arithmetic
//! evaluator, and subsystem boundaries used by the binary entry point and
//! parallel implementation tracks.
#![no_std]

extern crate alloc;

use fe_ulib::prelude::*;
use fe_ulib::term;

pub mod arith;
pub mod ast;
pub mod builtins;
pub mod escape;
pub mod exec;
pub mod expand;
pub mod interactive;
pub mod jobs;
pub mod os;
pub mod parse;
pub mod pattern;
pub mod shell;
pub mod trap;
pub mod vars;
pub mod wire;

pub use crate::interactive::history::History;
pub use crate::jobs::{Job, JobState, Jobs};
pub use crate::shell::{Exec, Flow, Opt, Options, SET_OPTIONS, SHOPT_OPTIONS, Shell};
pub use crate::trap::{TRAP_EXIT, TrapAction, Traps};

const HELP: &str = "\
Usage: sh [options] [command_file [argument ...]]
       sh [options] -c command_string [command_name [argument ...]]
       sh [options] -s [argument ...]

Options:
  -c STRING      Read commands from STRING
  -i             Force interactive mode
  -l, --login    Act as a login shell
  -s             Read commands from standard input
  -o OPTION      Enable a shell option
  +o OPTION      Disable a shell option
  -aefmnuvxC     Enable short shell options
  +aefmnuvxC     Disable short shell options
  --help         Show this help text and exit
";

fn find_short_opt(ch: char) -> Option<Opt> {
    SET_OPTIONS
        .iter()
        .find_map(|&(_, letter, opt)| (letter == Some(ch)).then_some(opt))
}

fn find_long_opt(name: &str) -> Option<Opt> {
    SET_OPTIONS
        .iter()
        .find_map(|&(opt_name, _, opt)| (opt_name == name).then_some(opt))
}

fn finish_exec(shell: &mut Shell, result: Exec<i32>) -> i32 {
    let code = match result {
        Ok(code) | Err(Flow::Exit(code)) | Err(Flow::Abort(code)) => code,
        Err(Flow::Interrupt) => 130,
        Err(Flow::Return(code)) => {
            shell.error("return: can only return from a function or sourced script");
            code
        }
        Err(Flow::Break(_)) => {
            shell.error("break: only meaningful in a loop");
            1
        }
        Err(Flow::Continue(_)) => {
            shell.error("continue: only meaningful in a loop");
            1
        }
    };
    shell.status = code;
    code
}

fn read_all_stdin() -> Result<String, fe_ulib::Errno> {
    let mut bytes = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        match os::read(0, &mut buf) {
            Ok(0) => break,
            Ok(n) => bytes.extend_from_slice(&buf[..n]),
            Err(fe_ulib::Errno::EINTR) => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// Entry point for `/bin/sh`.
pub fn run(args: Vec<String>) -> i32 {
    if let Some(code) = exec::maybe_run_subshell(&args) {
        return code;
    }

    let argv0 = args.first().cloned().unwrap_or_else(|| "sh".into());
    let mut shell = Shell::new(argv0.clone());
    if argv0.starts_with('-') {
        shell.opts.set(Opt::Login, true);
    }

    let mut command_string: Option<String> = None;
    let mut force_stdin = false;
    let mut force_interactive = false;
    let mut idx = 1;

    while idx < args.len() {
        let arg = &args[idx];
        if arg == "--" {
            idx += 1;
            break;
        }
        if arg == "--help" {
            let _ = os::write_all(1, HELP.as_bytes());
            return 0;
        }
        if arg == "--login" {
            shell.opts.set(Opt::Login, true);
            idx += 1;
            continue;
        }
        if arg == "-" {
            idx += 1;
            break;
        }
        let Some(prefix) = arg.chars().next().filter(|&c| c == '-' || c == '+') else {
            break;
        };
        if arg.len() == 1 {
            break;
        }
        if arg.starts_with("--") {
            os::warn(&format!("sh: {arg}: invalid option"));
            return 2;
        }
        let enable = prefix == '-';
        let mut chars = arg[1..].chars();
        idx += 1;
        while let Some(ch) = chars.next() {
            match ch {
                'c' if enable => {
                    let rest: String = chars.collect();
                    if !rest.is_empty() {
                        command_string = Some(rest);
                    } else if idx < args.len() {
                        command_string = Some(args[idx].clone());
                        idx += 1;
                    } else {
                        os::warn("sh: -c: option requires an argument");
                        return 2;
                    }
                    break;
                }
                's' if enable => force_stdin = true,
                'i' if enable => {
                    force_interactive = true;
                    shell.opts.set(Opt::Interactive, true);
                }
                'l' if enable => shell.opts.set(Opt::Login, true),
                'o' => {
                    let rest: String = chars.collect();
                    let name = if !rest.is_empty() {
                        rest
                    } else if idx < args.len() {
                        let value = args[idx].clone();
                        idx += 1;
                        value
                    } else {
                        os::warn("sh: -o: option requires an argument");
                        return 2;
                    };
                    match find_long_opt(&name) {
                        Some(opt) => shell.opts.set(opt, enable),
                        None => {
                            os::warn(&format!("sh: {name}: invalid option name"));
                            return 2;
                        }
                    }
                    break;
                }
                _ => match find_short_opt(ch) {
                    Some(opt) => shell.opts.set(opt, enable),
                    None => {
                        os::warn(&format!("sh: {prefix}{ch}: invalid option"));
                        return 2;
                    }
                },
            }
        }
        if command_string.is_some() {
            break;
        }
    }

    let code = if let Some(cmd) = command_string {
        if idx < args.len() {
            shell.name = args[idx].clone();
            shell.params = args[idx + 1..].to_vec();
        }
        let result = shell.run_source(&cmd, None);
        finish_exec(&mut shell, result)
    } else if !force_stdin && idx < args.len() {
        let path = args[idx].clone();
        shell.name = path.clone();
        shell.params = args[idx + 1..].to_vec();
        let result = shell.run_file(&path);
        finish_exec(&mut shell, result)
    } else {
        if idx < args.len() {
            shell.params = args[idx..].to_vec();
        }
        let is_interactive =
            force_interactive || (!force_stdin && term::is_terminal(&0) && term::is_terminal(&2));
        if is_interactive {
            shell.opts.set(Opt::Interactive, true);
            if let Err(flow) = interactive::load_startup_files(&mut shell) {
                finish_exec(&mut shell, Err(flow))
            } else {
                interactive::run_repl(&mut shell)
            }
        } else {
            match read_all_stdin() {
                Ok(source) => {
                    let result = shell.run_source(&source, None);
                    finish_exec(&mut shell, result)
                }
                Err(e) => {
                    shell.error(&format!("stdin: {e}"));
                    1
                }
            }
        }
    };

    shell.run_exit_trap();
    code
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn help_succeeds_and_bad_option_returns_usage_code() {
        assert_eq!(run(vec!["sh".into(), "--help".into()]), 0);
        assert_eq!(run(vec!["sh".into(), "--not-a-flag".into()]), 2);
        assert_eq!(run(vec!["sh".into(), "-c".into()]), 2);
    }

    #[test]
    fn unimplemented_stubs_return_errors() {
        let mut shell = Shell::new("sh".into());
        let program = parse::parse("echo hi").unwrap();
        assert!(shell.run_program(&program).is_err());
        assert!(shell.run_source("echo hi", None).is_err());
        assert!(shell.command_substitution(&program).is_err());
        assert!(
            builtins::dispatch(&mut shell, "echo", &["hi".into()])
                .unwrap()
                .is_err()
        );
        assert!(builtins::dispatch(&mut shell, "not_a_builtin", &[]).is_none());
        assert!(shell.jobs.resolve("%1").is_err());
        assert!(shell.traps.set(TRAP_EXIT, TrapAction::Ignore).is_err());
        assert!(shell.history.push("echo hi".into()).is_err());
        assert!(interactive::format_prompt(&mut shell, "$ ").is_err());
    }
}
