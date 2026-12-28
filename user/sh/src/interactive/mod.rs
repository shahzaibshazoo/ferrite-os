//! Interactive line editor, completion, syntax highlighting, prompts, and
//! startup files.
//!
//! Owned by Track 7.

use fe_ulib::prelude::*;
use fe_ulib::{fs, path, term};

use crate::parse::Parser;
use crate::shell::{Exec, Flow, Opt, Shell};

pub mod complete;
pub mod editor;
pub mod highlight;
pub mod history;
pub mod prompt;
pub mod startup;

#[cfg(test)]
mod tests;

/// Source startup files (`/etc/profile`, `~/.profile`, `~/.shrc`, or `$ENV`)
/// according to login and interactive flags.
pub fn load_startup_files(shell: &mut Shell) -> Exec<()> {
    startup::load_startup_files(shell)
}

/// Expand prompt escape sequences in `PS1` or `PS2`.
pub fn format_prompt(shell: &mut Shell, ps: &str) -> Result<String, String> {
    prompt::format_prompt(shell, ps)
}

/// Run the interactive read-eval-print loop until exit or EOF.
pub fn run_repl(shell: &mut Shell) -> i32 {
    let hist_path = history_file_path(shell);
    sync_history_limit(shell);
    if fs::exists(&hist_path) {
        let _ = shell.history.load(&hist_path);
    }

    let stdin_tty = term::is_terminal(&0);
    let out_fd = if term::is_terminal(&2) { 2 } else { 1 };
    if stdin_tty {
        let _ = shell.init_job_control();
    }

    let mut line_editor = editor::LineEditor::new(0, out_fd);
    let mut consecutive_eofs: u32 = 0;

    loop {
        let _ = shell.notify_jobs();
        if !shell.traps.is_empty() {
            let _ = shell.run_pending_traps();
        }
        sync_history_limit(shell);

        let outcome = if stdin_tty {
            line_editor.read_command(shell)
        } else {
            editor::read_non_tty_command(0, out_fd, shell)
        };

        let source = match outcome {
            editor::ReadOutcome::Line(src) => {
                consecutive_eofs = 0;
                src
            }
            editor::ReadOutcome::Interrupted => {
                consecutive_eofs = 0;
                shell.status = 130;
                continue;
            }
            editor::ReadOutcome::Eof => {
                if shell.option(Opt::Ignoreeof) && consecutive_eofs < 10 {
                    consecutive_eofs += 1;
                    shell.error("use \"exit\" to leave the shell");
                    continue;
                }
                if shell.jobs.has_stopped() && !shell.warned_stopped {
                    shell.warned_stopped = true;
                    shell.error("there are stopped jobs");
                    continue;
                }
                break;
            }
        };

        if source.trim().is_empty() {
            continue;
        }

        let histcontrol = shell.vars.value("HISTCONTROL").map(ToOwned::to_owned);
        let _ = shell
            .history
            .push_with_control(source.clone(), histcontrol.as_deref());

        shell.line = shell.line.saturating_add(1);
        let mut parser = Parser::new(&source, true);
        parser.set_line(shell.line);
        let program = match parser.parse_all(&shell.aliases) {
            Ok(prog) => prog,
            Err(err) => {
                shell.error(&err.message);
                shell.status = 2;
                continue;
            }
        };
        if program.items.is_empty() {
            continue;
        }

        shell.warned_stopped = false;
        match shell.run_program(&program) {
            Ok(code) => shell.status = code,
            Err(Flow::Exit(code)) => {
                shell.status = code;
                break;
            }
            Err(Flow::Abort(code)) => shell.status = code,
            Err(Flow::Interrupt) => shell.status = 130,
            Err(Flow::Return(code)) => {
                shell.error("return: can only return from a function or sourced script");
                shell.status = code;
            }
            Err(Flow::Break(_)) => {
                shell.error("break: only meaningful in a loop");
                shell.status = 1;
            }
            Err(Flow::Continue(_)) => {
                shell.error("continue: only meaningful in a loop");
                shell.status = 1;
            }
        }
    }

    let final_hist_path = history_file_path(shell);
    let _ = shell.history.save(&final_hist_path);
    shell.status
}

fn history_file_path(shell: &Shell) -> String {
    match shell.vars.value("HISTFILE").filter(|s| !s.is_empty()) {
        Some(custom) => custom.into(),
        None => path::join(&shell.home(), ".sh_history"),
    }
}

fn sync_history_limit(shell: &mut Shell) {
    if let Some(raw) = shell.vars.value("HISTSIZE")
        && let Ok(limit) = raw.trim().parse::<usize>()
    {
        shell.history.set_max_entries(limit);
    }
}
