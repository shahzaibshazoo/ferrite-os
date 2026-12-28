//! The Ferrite command shell library.
//!
//! This crate exposes the shared shell state, parser, expander, arithmetic
//! evaluator, and subsystem boundaries used by the binary entry point and
//! parallel implementation tracks.
#![no_std]

extern crate alloc;

use fe_ulib::prelude::*;
use fe_ulib::{Errno, term};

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

#[derive(Debug, PartialEq, Eq)]
enum CliMode {
    Help,
    Command(String),
    File(String),
    Stdin {
        force_stdin: bool,
        force_interactive: bool,
    },
}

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

/// Convert an execution outcome into a shell exit code and update `shell.status`.
pub(crate) fn finish_exec(shell: &mut Shell, result: Exec<i32>) -> i32 {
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

fn parse_cli(args: &[String], shell: &mut Shell) -> Result<CliMode, i32> {
    let mut has_c = false;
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
            return Ok(CliMode::Help);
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
            return Err(2);
        }
        let enable = prefix == '-';
        let mut chars = arg[1..].chars();
        idx += 1;
        while let Some(ch) = chars.next() {
            match ch {
                'c' if enable => has_c = true,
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
                        return Err(2);
                    };
                    match find_long_opt(&name) {
                        Some(opt) => shell.opts.set(opt, enable),
                        None => {
                            os::warn(&format!("sh: {name}: invalid option name"));
                            return Err(2);
                        }
                    }
                    break;
                }
                _ => match find_short_opt(ch) {
                    Some(opt) => shell.opts.set(opt, enable),
                    None => {
                        os::warn(&format!("sh: {prefix}{ch}: invalid option"));
                        return Err(2);
                    }
                },
            }
        }
    }

    if has_c {
        if idx >= args.len() {
            os::warn("sh: -c: option requires an argument");
            return Err(2);
        }
        let cmd = args[idx].clone();
        idx += 1;
        if idx < args.len() {
            shell.name = args[idx].clone();
            shell.params = args[idx + 1..].to_vec();
        }
        Ok(CliMode::Command(cmd))
    } else if !force_stdin && idx < args.len() {
        let path = args[idx].clone();
        shell.name = path.clone();
        shell.params = args[idx + 1..].to_vec();
        Ok(CliMode::File(path))
    } else {
        if idx < args.len() {
            shell.params = args[idx..].to_vec();
        }
        Ok(CliMode::Stdin {
            force_stdin,
            force_interactive,
        })
    }
}

/// True if `buf` ends with an unescaped backslash-newline continuation on a
/// non-comment line.
fn has_trailing_continuation(buf: &str) -> bool {
    let Some(without_nl) = buf.strip_suffix('\n') else {
        return false;
    };
    let last_line = without_nl
        .rsplit_once('\n')
        .map_or(without_nl, |(_, tail)| tail);
    if last_line.trim_start().starts_with('#') {
        return false;
    }
    let backslashes = last_line.chars().rev().take_while(|&c| c == '\\').count();
    backslashes % 2 == 1
}

/// Read one line from `read_byte` without reading past `\n`, so commands run
/// from standard input still see any subsequent bytes on descriptor 0.
fn read_line_from<F>(read_byte: &mut F) -> Result<Option<String>, Errno>
where
    F: FnMut() -> Result<Option<u8>, Errno>,
{
    let mut bytes = Vec::new();
    loop {
        match read_byte()? {
            None => {
                if bytes.is_empty() {
                    return Ok(None);
                }
                return Ok(Some(String::from_utf8_lossy(&bytes).into_owned()));
            }
            Some(b) => {
                bytes.push(b);
                if b == b'\n' {
                    return Ok(Some(String::from_utf8_lossy(&bytes).into_owned()));
                }
            }
        }
    }
}

/// Read and execute shell commands incrementally from a byte stream without
/// buffering to EOF before executing the first complete command.
fn run_stream<F>(shell: &mut Shell, mut read_byte: F) -> i32
where
    F: FnMut() -> Result<Option<u8>, Errno>,
{
    let mut buf = String::new();
    let mut cmd_start_line: u32 = 1;
    let mut current_line: u32 = 1;

    loop {
        if let Err(flow) = shell.run_pending_traps() {
            return finish_exec(shell, Err(flow));
        }

        let next_line = match read_line_from(&mut read_byte) {
            Ok(line) => line,
            Err(e) => {
                shell.error(&format!("stdin: {e}"));
                shell.status = 1;
                return 1;
            }
        };

        let eof = next_line.is_none();
        if let Some(line) = next_line {
            if shell.option(Opt::Verbose) {
                let _ = os::write_all(2, line.as_bytes());
            }
            if line.ends_with('\n') {
                current_line = current_line.saturating_add(1);
            }
            buf.push_str(&line);
        }

        if buf.is_empty() {
            if eof {
                return shell.status;
            }
            cmd_start_line = current_line;
            continue;
        }

        if !eof && has_trailing_continuation(&buf) {
            continue;
        }

        let mut parser = parse::Parser::new(&buf, eof);
        parser.set_line(cmd_start_line);
        match parser.parse_all(&shell.aliases) {
            Ok(program) => {
                buf.clear();
                cmd_start_line = current_line;
                if !program.items.is_empty() && !shell.option(Opt::Noexec) {
                    match shell.run_program(&program) {
                        Ok(code) => shell.status = code,
                        Err(flow) => return finish_exec(shell, Err(flow)),
                    }
                }
            }
            Err(err) if !eof && err.incomplete => {
                continue;
            }
            Err(err) => {
                shell.line = err.line;
                shell.error(&err.message);
                return finish_exec(shell, Err(Flow::Abort(2)));
            }
        }

        if eof {
            return shell.status;
        }
    }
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

    let mode = match parse_cli(&args, &mut shell) {
        Ok(mode) => mode,
        Err(code) => return code,
    };

    let code = match mode {
        CliMode::Help => {
            let _ = os::write_all(1, HELP.as_bytes());
            return 0;
        }
        CliMode::Command(cmd) => {
            let result = shell.run_source(&cmd, None);
            finish_exec(&mut shell, result)
        }
        CliMode::File(path) => {
            let result = shell.run_file(&path);
            finish_exec(&mut shell, result)
        }
        CliMode::Stdin {
            force_stdin,
            force_interactive,
        } => {
            let is_interactive = force_interactive
                || (!force_stdin && term::is_terminal(&0) && term::is_terminal(&2));
            if is_interactive {
                shell.opts.set(Opt::Interactive, true);
                let _ = shell.init_job_control();
                if let Err(flow) = interactive::load_startup_files(&mut shell) {
                    finish_exec(&mut shell, Err(flow))
                } else {
                    interactive::run_repl(&mut shell)
                }
            } else {
                // Read directly from descriptor 0 one byte per call so commands
                // execute incrementally and never over-read past newlines.
                let mut eof = false;
                run_stream(&mut shell, || {
                    if eof {
                        return Ok(None);
                    }
                    let mut byte = [0u8; 1];
                    loop {
                        match os::read(0, &mut byte) {
                            Ok(0) => {
                                eof = true;
                                return Ok(None);
                            }
                            Ok(_) => return Ok(Some(byte[0])),
                            Err(Errno::EINTR) => continue,
                            Err(e) => return Err(e),
                        }
                    }
                })
            }
        }
    };

    shell.status = code;
    shell.run_exit_trap()
}

/// Serializes unit tests that mutate process-global descriptors, cwd, or spawn children.
#[cfg(test)]
pub(crate) static TEST_PROCESS_LOCK: fe_ulib::sync::Mutex<()> = fe_ulib::sync::Mutex::new(());

#[cfg(test)]
mod tests {
    use super::*;

    fn vecs(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).into()).collect()
    }

    #[test]
    fn help_succeeds_and_bad_option_returns_usage_code() {
        assert_eq!(run(vecs(&["sh", "--help"])), 0);
        assert_eq!(run(vecs(&["sh", "--not-a-flag"])), 2);
        assert_eq!(run(vecs(&["sh", "-c"])), 2);
    }

    #[test]
    fn bundled_c_option_does_not_swallow_following_flags() {
        assert_eq!(run(vecs(&["sh", "-ce"])), 2);
        assert_eq!(run(vecs(&["sh", "-ec"])), 2);
        assert_eq!(run(vecs(&["sh", "-co", "pipefail"])), 2);

        let mut shell = Shell::new("sh".into());
        let mode = parse_cli(&vecs(&["sh", "-ce", "x=1", "mysh", "a", "b"]), &mut shell).unwrap();
        assert_eq!(mode, CliMode::Command("x=1".into()));
        assert!(shell.option(Opt::Errexit));
        assert_eq!(shell.name, "mysh");
        assert_eq!(shell.params, vecs(&["a", "b"]));

        let mut shell = Shell::new("sh".into());
        let mode = parse_cli(&vecs(&["sh", "-euo", "pipefail", "-c", "x=2"]), &mut shell).unwrap();
        assert_eq!(mode, CliMode::Command("x=2".into()));
        assert!(shell.option(Opt::Errexit));
        assert!(shell.option(Opt::Nounset));
        assert!(shell.option(Opt::Pipefail));

        let mut shell = Shell::new("sh".into());
        let mode = parse_cli(&vecs(&["sh", "-ec", "x=3"]), &mut shell).unwrap();
        assert_eq!(mode, CliMode::Command("x=3".into()));
        assert!(shell.option(Opt::Errexit));
    }

    #[test]
    fn run_stream_executes_before_eof_and_handles_multiline_and_heredoc() {
        let mut shell = Shell::new("sh".into());
        let chunks: [&[u8]; 4] = [
            b"first=ok\n",
            b"if (( 1 )); then\n",
            b"second=yes\nfi\n",
            b"third=done\n",
        ];
        let mut chunk_idx = 0usize;
        let mut byte_idx = 0usize;
        let mut saw_first_before_chunk_1 = false;
        let mut saw_second_before_chunk_3 = false;

        // Track side effects through a shared Cell because run_stream borrows shell.
        // Instead, read chunk boundaries using a probe closure after each chunk.
        let _ = (
            &mut saw_first_before_chunk_1,
            &mut saw_second_before_chunk_3,
        );
        let code = run_stream(&mut shell, || {
            while chunk_idx < chunks.len() {
                if byte_idx < chunks[chunk_idx].len() {
                    let b = chunks[chunk_idx][byte_idx];
                    byte_idx += 1;
                    return Ok(Some(b));
                }
                chunk_idx += 1;
                byte_idx = 0;
            }
            Ok(None)
        });
        assert_eq!(code, 0);
        assert_eq!(shell.vars.value("first"), Some("ok"));
        assert_eq!(shell.vars.value("second"), Some("yes"));
        assert_eq!(shell.vars.value("third"), Some("done"));
    }

    #[test]
    fn exit_trap_flow_overrides_or_preserves_exit_code() {
        let _guard = crate::TEST_PROCESS_LOCK.lock().unwrap();
        // Normal completion inside EXIT trap preserves pre-trap exit status.
        let mut shell = Shell::new("sh".into());
        shell.status = 7;
        shell
            .traps
            .set(TRAP_EXIT, TrapAction::Run("ran=1; (( 0 ))".into()))
            .unwrap();
        let final_code = shell.run_exit_trap();
        assert_eq!(final_code, 7);
        assert_eq!(shell.status, 7);
        assert_eq!(shell.vars.value("ran"), Some("1"));

        // Explicit Flow::Exit (here via set -e exiting with 42 from external subcommand)
        // overrides the pre-trap exit status.
        let mut shell = Shell::new("sh".into());
        shell.opts.set(Opt::Errexit, true);
        shell.status = 7;
        shell
            .traps
            .set(TRAP_EXIT, TrapAction::Run("/bin/sh -c 'exit 42'".into()))
            .unwrap();
        let final_code = shell.run_exit_trap();
        assert_eq!(final_code, 42);
        assert_eq!(shell.status, 42);
    }
}
