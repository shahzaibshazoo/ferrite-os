//! Navigation builtins: `cd` and `pwd`.

use fe_ulib::prelude::*;
use fe_ulib::{env, fs, path};

use crate::shell::{Exec, Opt, Shell};

use super::write_line;

/// Resolve a logical path as `cd -L` specifies, verifying each component before
/// collapsing `..`.
fn resolve_logical(curpath: &str) -> Result<String, String> {
    let mut stack: Vec<&str> = Vec::new();
    for comp in curpath.split('/') {
        match comp {
            "" | "." => {}
            ".." => {
                if !stack.is_empty() {
                    let prefix = format!("/{}", stack.join("/"));
                    match fs::metadata(&prefix) {
                        Ok(meta) if meta.is_dir() => {
                            stack.pop();
                        }
                        Ok(_) => return Err(format!("{prefix}: not a directory")),
                        Err(e) => return Err(format!("{prefix}: {e}")),
                    }
                }
            }
            part => stack.push(part),
        }
    }
    if stack.is_empty() {
        Ok("/".into())
    } else {
        Ok(format!("/{}", stack.join("/")))
    }
}

/// True if `candidate` refers to the same directory as `.`.
fn same_as_dot(candidate: &str) -> bool {
    let (Ok(a), Ok(b)) = (fs::metadata(candidate), fs::metadata(".")) else {
        return false;
    };
    a.ino() == b.ino() && a.dev() == b.dev()
}

/// True if `p` is an absolute path without `.` or `..` components.
fn is_clean_logical_pwd(p: &str) -> bool {
    p.starts_with('/') && !p.split('/').any(|c| c == "." || c == "..")
}

/// Search `CDPATH` for a relative directory `target`.
///
/// Returns `(resolved_path, should_print)`.
fn search_cdpath(shell: &Shell, target: &str) -> Option<(String, bool)> {
    let cdpath = shell.vars.value("CDPATH")?;
    if cdpath.is_empty() {
        return None;
    }
    for entry in cdpath.split(':') {
        let candidate = if entry.is_empty() {
            target.to_string()
        } else {
            path::join(entry, target)
        };
        if fs::metadata(&candidate).is_ok_and(|m| m.is_dir()) {
            return Some((candidate, !entry.is_empty()));
        }
    }
    None
}

/// `cd [-L | -P] [dir]`
pub fn cd(shell: &mut Shell, args: &[String]) -> Exec<i32> {
    let mut physical = false;
    let mut idx = 0;

    while idx < args.len() {
        let arg = &args[idx];
        if arg == "--" {
            idx += 1;
            break;
        }
        if arg == "-" || !arg.starts_with('-') {
            break;
        }
        for ch in arg[1..].chars() {
            match ch {
                'L' => physical = false,
                'P' => physical = true,
                _ => {
                    shell.error(&format!("cd: -{ch}: invalid option"));
                    return Ok(2);
                }
            }
        }
        idx += 1;
    }

    let rest = &args[idx..];
    if rest.len() > 1 {
        shell.error("cd: too many arguments");
        return Ok(1);
    }

    let old_pwd = shell.pwd();
    let mut print_dir = false;
    let target = match rest.first().map(String::as_str) {
        None => match shell.vars.value("HOME") {
            Some(home) if !home.is_empty() => home.to_string(),
            _ => {
                shell.error("cd: HOME not set");
                return Ok(1);
            }
        },
        Some("-") => match shell.vars.value("OLDPWD") {
            Some(prev) if !prev.is_empty() => {
                print_dir = true;
                prev.to_string()
            }
            _ => {
                shell.error("cd: OLDPWD not set");
                return Ok(1);
            }
        },
        Some(dir) => {
            if dir.is_empty() {
                ".".into()
            } else {
                let relative_for_cdpath = !dir.starts_with('/')
                    && dir != "."
                    && dir != ".."
                    && !dir.starts_with("./")
                    && !dir.starts_with("../");
                if relative_for_cdpath
                    && let Some((found, should_print)) = search_cdpath(shell, dir)
                {
                    print_dir = should_print;
                    found
                } else {
                    dir.to_string()
                }
            }
        }
    };

    let new_pwd = if physical {
        if let Err(e) = env::set_current_dir(&target) {
            shell.error(&format!("cd: {target}: {e}"));
            return Ok(1);
        }
        match env::current_dir() {
            Ok(dir) => dir,
            Err(_) => fs::canonicalize(&target).unwrap_or(target),
        }
    } else {
        let curpath = if target.starts_with('/') {
            target.clone()
        } else {
            path::join(&old_pwd, &target)
        };
        let logical = match resolve_logical(&curpath) {
            Ok(p) => p,
            Err(msg) => {
                shell.error(&format!("cd: {msg}"));
                return Ok(1);
            }
        };
        if let Err(e) = env::set_current_dir(&logical) {
            shell.error(&format!("cd: {target}: {e}"));
            return Ok(1);
        }
        logical
    };

    let mut status = 0;
    for (name, value) in [("OLDPWD", old_pwd), ("PWD", new_pwd.clone())] {
        if let Err(msg) = shell.vars.set(name, value) {
            shell.error(&format!("cd: {msg}"));
            status = 1;
        } else if shell.option(Opt::Allexport) {
            shell.vars.set_exported(name, true);
        }
    }

    if print_dir && write_line(shell, "cd", &new_pwd).is_err() {
        return Ok(1);
    }
    Ok(status)
}

/// `pwd [-L | -P]`
pub fn pwd(shell: &mut Shell, args: &[String]) -> Exec<i32> {
    let mut physical = false;
    for arg in args {
        if arg == "--" {
            break;
        }
        if !arg.starts_with('-') || arg == "-" {
            break;
        }
        for ch in arg[1..].chars() {
            match ch {
                'L' => physical = false,
                'P' => physical = true,
                _ => {
                    shell.error(&format!("pwd: -{ch}: invalid option"));
                    return Ok(2);
                }
            }
        }
    }

    let dir = if !physical
        && let Some(logical) = shell.vars.value("PWD")
        && is_clean_logical_pwd(logical)
        && same_as_dot(logical)
    {
        logical.to_string()
    } else {
        match env::current_dir() {
            Ok(d) => d,
            Err(e) => {
                shell.error(&format!("pwd: {e}"));
                return Ok(1);
            }
        }
    };

    if write_line(shell, "pwd", &dir).is_err() {
        return Ok(1);
    }
    Ok(0)
}
