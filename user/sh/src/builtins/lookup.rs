//! Alias and command lookup builtins: `alias`, `unalias`, `type`, `command`, and `which`.

use fe_ulib::prelude::*;
use fe_ulib::{fs, path};

use crate::parse::KEYWORDS;
use crate::shell::{Exec, Shell};

use super::test_cmd::check_access;
use super::{dispatch, is_builtin, single_quote, write_line};

const DEFAULT_PATH: &str = "/bin:/usr/bin";

/// True if `p` is an existing regular file with execute permission.
pub(super) fn is_executable_file(p: &str) -> bool {
    fs::metadata(p).is_ok_and(|m| m.is_file() && check_access(&m, 1))
}

/// Search `PATH` (or `DEFAULT_PATH` when `default_path` is true) for
/// executables named `name`.
pub(super) fn search_path(shell: &Shell, name: &str, default_path: bool, all: bool) -> Vec<String> {
    if name.is_empty() {
        return Vec::new();
    }
    if name.contains('/') {
        if is_executable_file(name) {
            return vec![name.to_string()];
        }
        return Vec::new();
    }

    // Consult Track 5's `find_in_path` first when looking for a single match
    // on the user's PATH, then fall back to direct PATH traversal.
    if !all
        && !default_path
        && let Some(found) = shell.find_in_path(name)
    {
        return vec![found];
    }

    let path_str = if default_path {
        DEFAULT_PATH
    } else {
        match shell.vars.value("PATH") {
            Some(p) if !p.is_empty() => p,
            _ => return Vec::new(),
        }
    };

    let mut matches = Vec::new();
    for dir in path_str.split(':') {
        let dir = if dir.is_empty() { "." } else { dir };
        let candidate = path::join(dir, name);
        if is_executable_file(&candidate) {
            if !matches.contains(&candidate) {
                matches.push(candidate);
            }
            if !all {
                break;
            }
        }
    }
    matches
}

fn is_valid_alias_name(name: &str) -> bool {
    !name.is_empty()
        && !name
            .chars()
            .any(|c| matches!(c, '/' | '=' | '$' | '`' | '\'' | '"' | ' ' | '\t' | '\n'))
}

/// `alias [-p] [name[=value] ...]`
pub fn alias(shell: &mut Shell, args: &[String]) -> Exec<i32> {
    let mut print_all = false;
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
                'p' => print_all = true,
                _ => {
                    shell.error(&format!("alias: -{ch}: invalid option"));
                    return Ok(2);
                }
            }
        }
        idx += 1;
    }

    let rest = &args[idx..];
    if print_all || rest.is_empty() {
        let lines: Vec<String> = shell
            .aliases
            .iter()
            .map(|(k, v)| format!("alias {k}={}", single_quote(v)))
            .collect();
        for line in lines {
            if write_line(shell, "alias", &line).is_err() {
                return Ok(1);
            }
        }
        if rest.is_empty() {
            return Ok(0);
        }
    }

    let mut status = 0;
    for arg in rest {
        if let Some((name, value)) = arg.split_once('=')
            && !name.is_empty()
        {
            if !is_valid_alias_name(name) {
                shell.error(&format!("alias: `{name}': invalid alias name"));
                status = 1;
                continue;
            }
            shell.aliases.insert(name.to_string(), value.to_string());
        } else if let Some(val) = shell.aliases.get(arg) {
            let line = format!("alias {arg}={}", single_quote(val));
            if write_line(shell, "alias", &line).is_err() {
                return Ok(1);
            }
        } else {
            shell.error(&format!("alias: {arg}: not found"));
            status = 1;
        }
    }
    Ok(status)
}

/// `unalias [-a] name [name ...]`
pub fn unalias(shell: &mut Shell, args: &[String]) -> Exec<i32> {
    let mut remove_all = false;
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
                'a' => remove_all = true,
                _ => {
                    shell.error(&format!("unalias: -{ch}: invalid option"));
                    return Ok(2);
                }
            }
        }
        idx += 1;
    }

    if remove_all {
        shell.aliases.clear();
        return Ok(0);
    }

    let rest = &args[idx..];
    if rest.is_empty() {
        shell.error("unalias: usage: unalias [-a] name [name ...]");
        return Ok(2);
    }

    let mut status = 0;
    for name in rest {
        if shell.aliases.remove(name).is_none() {
            shell.error(&format!("unalias: {name}: not found"));
            status = 1;
        }
    }
    Ok(status)
}

/// `type [-afptP] name [name ...]`
pub fn type_cmd(shell: &mut Shell, args: &[String]) -> Exec<i32> {
    let mut show_all = false;
    let mut no_func = false;
    let mut type_only = false;
    let mut path_only = false;
    let mut force_path = false;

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
                'a' => show_all = true,
                'f' => no_func = true,
                't' => {
                    type_only = true;
                    path_only = false;
                    force_path = false;
                }
                'p' => {
                    path_only = true;
                    type_only = false;
                    force_path = false;
                }
                'P' => {
                    force_path = true;
                    type_only = false;
                    path_only = false;
                }
                _ => {
                    shell.error(&format!("type: -{ch}: invalid option"));
                    return Ok(2);
                }
            }
        }
        idx += 1;
    }

    let mut status = 0;
    for name in &args[idx..] {
        if force_path {
            let paths = search_path(shell, name, false, show_all);
            if paths.is_empty() {
                status = 1;
            } else {
                for p in paths {
                    if write_line(shell, "type", &p).is_err() {
                        return Ok(1);
                    }
                }
            }
            continue;
        }

        let mut found = false;

        if let Some(val) = shell.aliases.get(name) {
            found = true;
            if type_only {
                if write_line(shell, "type", "alias").is_err() {
                    return Ok(1);
                }
            } else if !path_only {
                let line = format!("{name} is aliased to `{val}'");
                if write_line(shell, "type", &line).is_err() {
                    return Ok(1);
                }
            }
            if !show_all {
                continue;
            }
        }

        if KEYWORDS.contains(&name.as_str()) {
            found = true;
            if type_only {
                if write_line(shell, "type", "keyword").is_err() {
                    return Ok(1);
                }
            } else if !path_only {
                let line = format!("{name} is a shell keyword");
                if write_line(shell, "type", &line).is_err() {
                    return Ok(1);
                }
            }
            if !show_all {
                continue;
            }
        }

        if !no_func && let Some(func) = shell.functions.get(name) {
            found = true;
            if type_only {
                if write_line(shell, "type", "function").is_err() {
                    return Ok(1);
                }
            } else if !path_only {
                let line = format!("{name} is a function\n{}", func.source);
                if write_line(shell, "type", &line).is_err() {
                    return Ok(1);
                }
            }
            if !show_all {
                continue;
            }
        }

        if is_builtin(name) {
            found = true;
            if type_only {
                if write_line(shell, "type", "builtin").is_err() {
                    return Ok(1);
                }
            } else if !path_only {
                let line = format!("{name} is a shell builtin");
                if write_line(shell, "type", &line).is_err() {
                    return Ok(1);
                }
            }
            if !show_all {
                continue;
            }
        }

        let paths = search_path(shell, name, false, show_all);
        for p in paths {
            found = true;
            let line = if type_only {
                "file".into()
            } else if path_only {
                p
            } else {
                format!("{name} is {p}")
            };
            if write_line(shell, "type", &line).is_err() {
                return Ok(1);
            }
        }

        if !found {
            if !type_only && !path_only {
                shell.error(&format!("type: {name}: not found"));
            }
            status = 1;
        }
    }

    Ok(status)
}

/// `command [-pVv] command_name [arg ...]`
pub fn command(shell: &mut Shell, args: &[String]) -> Exec<i32> {
    let mut default_path = false;
    let mut brief = false;
    let mut verbose = false;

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
                'p' => default_path = true,
                'v' => {
                    brief = true;
                    verbose = false;
                }
                'V' => {
                    verbose = true;
                    brief = false;
                }
                _ => {
                    shell.error(&format!("command: -{ch}: invalid option"));
                    return Ok(2);
                }
            }
        }
        idx += 1;
    }

    let rest = &args[idx..];
    if rest.is_empty() {
        return Ok(0);
    }

    if brief || verbose {
        let mut status = 0;
        for name in rest {
            if let Some(val) = shell.aliases.get(name) {
                let line = if brief {
                    format!("alias {name}={}", single_quote(val))
                } else {
                    format!("{name} is aliased to `{val}'")
                };
                if write_line(shell, "command", &line).is_err() {
                    return Ok(1);
                }
            } else if KEYWORDS.contains(&name.as_str()) {
                let line = if brief {
                    name.clone()
                } else {
                    format!("{name} is a shell keyword")
                };
                if write_line(shell, "command", &line).is_err() {
                    return Ok(1);
                }
            } else if is_builtin(name) {
                let line = if brief {
                    name.clone()
                } else {
                    format!("{name} is a shell builtin")
                };
                if write_line(shell, "command", &line).is_err() {
                    return Ok(1);
                }
            } else if shell.functions.contains_key(name) {
                let line = if brief {
                    name.clone()
                } else {
                    format!("{name} is a function")
                };
                if write_line(shell, "command", &line).is_err() {
                    return Ok(1);
                }
            } else if let Some(found) = search_path(shell, name, default_path, false)
                .into_iter()
                .next()
            {
                let line = if brief {
                    found
                } else {
                    format!("{name} is {found}")
                };
                if write_line(shell, "command", &line).is_err() {
                    return Ok(1);
                }
            } else {
                if verbose {
                    shell.error(&format!("command: {name}: not found"));
                }
                status = 1;
            }
        }
        return Ok(status);
    }

    // Execution mode: bypass shell functions.
    let cmd = &rest[0];
    let cmd_args = &rest[1..];
    if let Some(res) = dispatch(shell, cmd, cmd_args) {
        return res;
    }
    if default_path {
        let saved_path = shell.vars.get("PATH").cloned();
        let _ = shell.vars.set("PATH", DEFAULT_PATH.into());
        let result = shell.call_external(cmd, cmd_args);
        match saved_path {
            Some(var) => {
                if let Some(val) = var.scalar() {
                    let _ = shell.vars.set("PATH", val.into());
                } else {
                    let _ = shell.vars.unset("PATH");
                }
                shell.vars.set_exported("PATH", var.exported);
            }
            None => {
                let _ = shell.vars.unset("PATH");
            }
        }
        result
    } else {
        shell.call_external(cmd, cmd_args)
    }
}

/// `which [-a] name [name ...]`
pub fn which(shell: &mut Shell, args: &[String]) -> Exec<i32> {
    let mut show_all = false;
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
                'a' => show_all = true,
                _ => {
                    shell.error(&format!("which: -{ch}: invalid option"));
                    return Ok(2);
                }
            }
        }
        idx += 1;
    }

    let rest = &args[idx..];
    if rest.is_empty() {
        return Ok(1);
    }

    let mut status = 0;
    for name in rest {
        let matches = search_path(shell, name, false, show_all);
        if matches.is_empty() {
            status = 1;
        } else {
            for p in matches {
                if write_line(shell, "which", &p).is_err() {
                    return Ok(1);
                }
            }
        }
    }
    Ok(status)
}
