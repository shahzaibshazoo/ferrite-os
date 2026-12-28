//! Command execution engine, redirections, pipelines, and subshells.
//!
//! Owned by Track 5. All entry points currently return explicit errors until
//! execution is implemented.

use fe_ulib::prelude::*;

use crate::ast::Program;
use crate::shell::{Exec, Shell};

/// Intercept internal subshell worker invocations before normal CLI parsing.
///
/// Track 5 defines the internal flag and serialized state handoff over a pipe
/// or descriptor because Ferrite has `spawn` and no `fork`.
pub fn maybe_run_subshell(args: &[String]) -> Option<i32> {
    let _ = args;
    None
}

impl Shell {
    /// Execute a parsed program and return its exit status.
    pub fn run_program(&mut self, program: &Program) -> Exec<i32> {
        let _ = program;
        Err(self.fatal("command execution is not implemented yet", 1))
    }

    /// Parse and execute shell source text, optionally attributing diagnostics
    /// to `name`.
    pub fn run_source(&mut self, source: &str, name: Option<&str>) -> Exec<i32> {
        let _ = (source, name);
        Err(self.fatal("script execution is not implemented yet", 1))
    }

    /// Read and execute a shell script file.
    pub fn run_file(&mut self, path: &str) -> Exec<i32> {
        let _ = path;
        Err(self.fatal("script file execution is not implemented yet", 1))
    }

    /// Execute `program` in a subshell and capture its standard output with
    /// trailing newlines stripped.
    pub fn command_substitution(&mut self, program: &Program) -> Exec<String> {
        let _ = program;
        Err(self.fatal("command substitution is not implemented yet", 1))
    }

    /// Search `PATH` for an executable command named `name`.
    pub fn find_in_path(&self, name: &str) -> Option<String> {
        let _ = name;
        None
    }

    /// Implement the `exec` builtin (replace the shell image or keep
    /// redirections).
    pub fn exec_replace(&mut self, args: &[String]) -> Exec<i32> {
        let _ = args;
        Err(self.fatal("exec is not implemented yet", 1))
    }

    /// Invoke an external program directly, bypassing shell functions.
    pub fn call_external(&mut self, name: &str, args: &[String]) -> Exec<i32> {
        let _ = (name, args);
        Err(self.fatal("external command execution is not implemented yet", 1))
    }
}
