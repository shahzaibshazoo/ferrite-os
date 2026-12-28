//! Builtin command registry and dispatch.
//!
//! Owned by Track 6. Track 5 dispatches builtins through [`dispatch`] and
//! [`dispatch_declaration`], and Track 7 queries [`names`] and
//! [`options_for`] for completion and syntax highlighting.

use fe_ulib::prelude::*;

use crate::ast::Arg;
use crate::shell::{Exec, Shell};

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
    let _ = name;
    &[]
}

/// Dispatch an ordinary builtin command with expanded arguments.
///
/// Returns `None` if `name` is not a builtin.
pub fn dispatch(shell: &mut Shell, name: &str, args: &[String]) -> Option<Exec<i32>> {
    if !is_builtin(name) {
        return None;
    }
    let _ = args;
    Some(Err(shell.fatal(
        &format!("{name}: builtin is not implemented yet"),
        1,
    )))
}

/// Dispatch a declaration builtin (`export`, `readonly`, `local`, `declare`,
/// `typeset`) with raw parsed arguments so array assignments stay intact.
///
/// Returns `None` if `name` is not a declaration builtin.
pub fn dispatch_declaration(shell: &mut Shell, name: &str, args: &[Arg]) -> Option<Exec<i32>> {
    if !is_declaration(name) {
        return None;
    }
    let _ = args;
    Some(Err(shell.fatal(
        &format!("{name}: builtin is not implemented yet"),
        1,
    )))
}
