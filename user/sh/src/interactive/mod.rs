//! Interactive line editor, completion, syntax highlighting, prompts, and
//! startup files.
//!
//! Owned by Track 7. Interactive entry points return explicit errors until
//! implemented.

use fe_ulib::prelude::*;

use crate::shell::{Exec, Shell};

pub mod history;

/// Source startup files (`/etc/profile`, `~/.profile`, `~/.shrc`) according to
/// login and interactive flags.
pub fn load_startup_files(shell: &mut Shell) -> Exec<()> {
    Err(shell.fatal("startup files are not implemented yet", 1))
}

/// Run the interactive read-eval-print loop until exit or EOF.
pub fn run_repl(shell: &mut Shell) -> i32 {
    shell.error("interactive mode is not implemented yet");
    1
}

/// Expand prompt escape sequences in `PS1` or `PS2`.
pub fn format_prompt(shell: &mut Shell, ps: &str) -> Result<String, String> {
    let _ = (shell, ps);
    Err("prompt expansion is not implemented yet".into())
}
