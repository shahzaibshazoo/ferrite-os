//! Interactive line editor, completion, syntax highlighting, prompts, and
//! startup files.
//!
//! Owned by Track 7.

use fe_ulib::prelude::*;

use crate::shell::{Exec, Shell};

pub mod complete;
pub mod highlight;
pub mod history;
pub mod prompt;
pub mod startup;

/// Source startup files (`/etc/profile`, `~/.profile`, `~/.shrc`, or `$ENV`)
/// according to login and interactive flags.
pub fn load_startup_files(shell: &mut Shell) -> Exec<()> {
    startup::load_startup_files(shell)
}

/// Run the interactive read-eval-print loop until exit or EOF.
pub fn run_repl(shell: &mut Shell) -> i32 {
    shell.error("interactive mode is not implemented yet");
    1
}

/// Expand prompt escape sequences in `PS1` or `PS2`.
pub fn format_prompt(shell: &mut Shell, ps: &str) -> Result<String, String> {
    prompt::format_prompt(shell, ps)
}
