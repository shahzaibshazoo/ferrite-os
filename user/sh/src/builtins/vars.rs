//! Variable, declaration, option, and argument builtins:
//! `export`, `readonly`, `local`, `declare`, `typeset`, `unset`, `set`,
//! `shopt`, `shift`, `getopts`, and `let`.

use alloc::collections::BTreeMap;
use fe_ulib::prelude::*;

use crate::ast::{Arg, Assign, AssignValue};
use crate::parse::is_name;
use crate::shell::{Exec, Opt, SET_OPTIONS, SHOPT_OPTIONS, Shell};
use crate::vars::{Value, Var};

use super::{parse_i64, single_quote, write_line};

/// Format a variable value for reusable shell printing.
fn format_var_value(value: &Value) -> Option<String> {
    match value {
        Value::Unset => None,
        Value::Scalar(s) => Some(single_quote(s)),
        Value::Array(map) => {
            let mut out = String::from("(");
            for (i, (k, v)) in map.iter().enumerate() {
                if i > 0 {
                    out.push(' ');
                }
                out.push_str(&format!("[{k}]={}", single_quote(v)));
            }
            out.push(')');
            Some(out)
        }
    }
}

/// Format a `declare` attribute flag string for a variable.
fn format_declare_line(name: &str, var: &Var) -> String {
    let mut flags = String::new();
    if matches!(var.value, Value::Array(_)) {
        flags.push('a');
    }
    if var.readonly {
        flags.push('r');
    }
    if var.exported {
        flags.push('x');
    }
    let flag_part = if flags.is_empty() {
        "--".to_string()
    } else {
        format!("-{flags}")
    };
    match format_var_value(&var.value) {
        Some(val) => format!("declare {flag_part} {name}={val}"),
        None => format!("declare {flag_part} {name}"),
    }
}

fn format_export_line(name: &str, var: &Var) -> String {
    match &var.value {
        Value::Unset => format!("export {name}"),
        Value::Scalar(s) => format!("export {name}={}", single_quote(s)),
        Value::Array(map) => match map.get(&0) {
            Some(s) => format!("export {name}={}", single_quote(s)),
            None => format!("export {name}"),
        },
    }
}

fn format_readonly_line(name: &str, var: &Var) -> String {
    match &var.value {
        Value::Unset => format!("readonly {name}"),
        Value::Scalar(s) => format!("readonly {name}={}", single_quote(s)),
        Value::Array(_) => {
            let val = format_var_value(&var.value).unwrap_or_else(|| "()".into());
            format!("readonly -a {name}={val}")
        }
    }
}

/// One normalized argument to a declaration builtin.
enum DeclItem<'a> {
    Word(String),
    Assign(&'a Assign),
}

/// Expand `&[Arg]` into `DeclItem`s, preserving raw `Arg::Assign` entries.
fn expand_decl_args<'a>(shell: &mut Shell, args: &'a [Arg]) -> Exec<Vec<DeclItem<'a>>> {
    let mut items = Vec::with_capacity(args.len());
    for arg in args {
        match arg {
            Arg::Assign(a) => items.push(DeclItem::Assign(a)),
            Arg::Word(w) => {
                let mut words = Vec::new();
                shell.expand_word_into(w, &mut words)?;
                for word in words {
                    items.push(DeclItem::Word(word));
                }
            }
        }
    }
    Ok(items)
}

/// Split an expanded `name[idx]+=value` or `name=value` word if it has an `=`.
struct ParsedWordAssign<'a> {
    name: &'a str,
    index: Option<&'a str>,
    append: bool,
    value: &'a str,
}

fn split_word_assign(word: &str) -> Option<ParsedWordAssign<'_>> {
    let (lhs, value) = word.split_once('=')?;
    let (lhs, append) = match lhs.strip_suffix('+') {
        Some(base) => (base, true),
        None => (lhs, false),
    };
    let (name, index) = if let Some((base, rest)) = lhs.split_once('[')
        && let Some(idx) = rest.strip_suffix(']')
    {
        (base, Some(idx))
    } else {
        (lhs, None)
    };
    Some(ParsedWordAssign {
        name,
        index,
        append,
        value,
    })
}

/// Apply a parsed AST `Assign` to `shell.vars`.
fn apply_ast_assign(shell: &mut Shell, assign: &Assign) -> Exec<()> {
    if let Some(idx_word) = &assign.index {
        let idx = shell.arithmetic(idx_word)?;
        let rhs = match &assign.value {
            AssignValue::Scalar(w) => shell.expand_assignment(w)?,
            AssignValue::Array(_) => {
                return Err(shell.fatal(
                    &format!("{}: cannot assign array to array element", assign.name),
                    1,
                ));
            }
        };
        let value = if assign.append {
            let mut prev = shell
                .vars
                .element(&assign.name, idx)
                .unwrap_or("")
                .to_string();
            prev.push_str(&rhs);
            prev
        } else {
            rhs
        };
        let res = shell.vars.set_element(&assign.name, idx, value);
        return shell.after_set(&assign.name, res);
    }

    match &assign.value {
        AssignValue::Scalar(word) => {
            let rhs = shell.expand_assignment(word)?;
            let res = if assign.append {
                shell.vars.append(&assign.name, &rhs)
            } else {
                shell.vars.set(&assign.name, rhs)
            };
            shell.after_set(&assign.name, res)
        }
        AssignValue::Array(elements) => {
            let array = shell.expand_array(elements, &assign.name, assign.append)?;
            let res = shell.vars.set_array(&assign.name, array);
            shell.after_set(&assign.name, res)
        }
    }
}

/// Apply a string-form assignment (`name=val`, `name+=val`, `name[idx]=val`).
fn apply_word_assign(shell: &mut Shell, parsed: &ParsedWordAssign<'_>) -> Exec<()> {
    if let Some(idx_expr) = parsed.index {
        let idx = shell.arithmetic_text(idx_expr)?;
        let value = if parsed.append {
            let mut prev = shell
                .vars
                .element(parsed.name, idx)
                .unwrap_or("")
                .to_string();
            prev.push_str(parsed.value);
            prev
        } else {
            parsed.value.to_string()
        };
        let res = shell.vars.set_element(parsed.name, idx, value);
        return shell.after_set(parsed.name, res);
    }

    let res = if parsed.append {
        shell.vars.append(parsed.name, parsed.value)
    } else {
        shell.vars.set(parsed.name, parsed.value.to_string())
    };
    shell.after_set(parsed.name, res)
}

/// Ensure variable is an array when `-a` is passed without an array value.
fn ensure_array(shell: &mut Shell, name: &str) -> Exec<()> {
    let existing = shell.vars.get(name).map(|v| &v.value);
    match existing {
        Some(Value::Array(_)) => Ok(()),
        Some(Value::Scalar(s)) => {
            let mut map = BTreeMap::new();
            map.insert(0, s.clone());
            let res = shell.vars.set_array(name, map);
            shell.after_set(name, res)
        }
        Some(Value::Unset) | None => {
            let res = shell.vars.set_array(name, BTreeMap::new());
            shell.after_set(name, res)
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DeclKind {
    Export,
    Readonly,
    Local,
    Declare,
}

fn run_declaration(
    shell: &mut Shell,
    builtin: &str,
    kind: DeclKind,
    items: &[DeclItem<'_>],
) -> Exec<i32> {
    let mut print_mode = false;
    let mut unexport = false;
    let mut set_export = kind == DeclKind::Export;
    let mut set_readonly = kind == DeclKind::Readonly;
    let mut set_array = false;
    let mut func_mode = false;
    let mut func_names_only = false;
    let mut global_mode = false;

    let mut idx = 0;
    while idx < items.len() {
        let DeclItem::Word(arg) = &items[idx] else {
            break;
        };
        if arg == "--" {
            idx += 1;
            break;
        }
        let first = arg.chars().next();
        if !matches!(first, Some('-') | Some('+')) || arg.len() == 1 {
            break;
        }
        let plus = first == Some('+');
        // `+` options are only supported by `declare` / `typeset` (and `local`).
        if plus && !matches!(kind, DeclKind::Declare | DeclKind::Local) {
            shell.error(&format!("{builtin}: {arg}: invalid option"));
            return Ok(2);
        }
        for ch in arg[1..].chars() {
            match (kind, plus, ch) {
                (DeclKind::Export, false, 'p') => print_mode = true,
                (DeclKind::Export, false, 'n') => {
                    unexport = true;
                    set_export = false;
                }
                (DeclKind::Export, false, 'f') => func_mode = true,

                (DeclKind::Readonly, false, 'p') => print_mode = true,
                (DeclKind::Readonly, false, 'a') => set_array = true,
                (DeclKind::Readonly, false, 'f') => func_mode = true,

                (DeclKind::Local, false, 'p') => print_mode = true,
                (DeclKind::Local, false, 'a') => set_array = true,
                (DeclKind::Local, false, 'r') => set_readonly = true,
                (DeclKind::Local, false, 'x') => {
                    set_export = true;
                    unexport = false;
                }
                (DeclKind::Local, true, 'x') => {
                    set_export = false;
                    unexport = true;
                }

                (DeclKind::Declare, false, 'p') => print_mode = true,
                (DeclKind::Declare, false, 'a') => set_array = true,
                (DeclKind::Declare, false, 'r') => set_readonly = true,
                (DeclKind::Declare, false, 'x') => {
                    set_export = true;
                    unexport = false;
                }
                (DeclKind::Declare, true, 'x') => {
                    set_export = false;
                    unexport = true;
                }
                (DeclKind::Declare, false, 'f') => func_mode = true,
                (DeclKind::Declare, false, 'F') => {
                    func_mode = true;
                    func_names_only = true;
                }
                (DeclKind::Declare, false, 'g') => global_mode = true,
                _ => {
                    let prefix = if plus { '+' } else { '-' };
                    shell.error(&format!("{builtin}: {prefix}{ch}: invalid option"));
                    return Ok(2);
                }
            }
        }
        idx += 1;
    }

    let rest = &items[idx..];

    if kind == DeclKind::Local && shell.function_depth == 0 {
        shell.error("local: can only be used in a function");
        return Ok(1);
    }

    // Printing functions (`declare -f`, `declare -F`, `export -fp`).
    if func_mode {
        if rest.is_empty() {
            let mut lines = Vec::new();
            for (fname, func) in &shell.functions {
                if func_names_only {
                    lines.push(format!("declare -f {fname}"));
                } else {
                    lines.push(func.source.clone());
                }
            }
            for line in lines {
                if write_line(shell, builtin, &line).is_err() {
                    return Ok(1);
                }
            }
            return Ok(0);
        }
        let mut status = 0;
        for item in rest {
            let name = match item {
                DeclItem::Word(w) => w.as_str(),
                DeclItem::Assign(a) => a.name.as_str(),
            };
            if let Some(func) = shell.functions.get(name) {
                if print_mode || kind == DeclKind::Declare {
                    let line = if func_names_only {
                        format!("declare -f {name}")
                    } else {
                        func.source.clone()
                    };
                    if write_line(shell, builtin, &line).is_err() {
                        return Ok(1);
                    }
                }
            } else {
                if !func_names_only {
                    shell.error(&format!("{builtin}: {name}: not a function"));
                }
                status = 1;
            }
        }
        return Ok(status);
    }

    // Listing mode when `-p` is set or no operands are given.
    if print_mode || rest.is_empty() {
        let mut status = 0;
        if rest.is_empty() {
            let lines: Vec<String> = shell
                .vars
                .iter()
                .filter(|(_, var)| match kind {
                    DeclKind::Export => var.exported,
                    DeclKind::Readonly => {
                        var.readonly && (!set_array || matches!(var.value, Value::Array(_)))
                    }
                    DeclKind::Local | DeclKind::Declare => {
                        (!set_export || var.exported)
                            && (!set_readonly || var.readonly)
                            && (!set_array || matches!(var.value, Value::Array(_)))
                    }
                })
                .map(|(name, var)| match kind {
                    DeclKind::Export => format_export_line(name, var),
                    DeclKind::Readonly => format_readonly_line(name, var),
                    DeclKind::Local | DeclKind::Declare => format_declare_line(name, var),
                })
                .collect();
            for line in lines {
                if write_line(shell, builtin, &line).is_err() {
                    return Ok(1);
                }
            }
            return Ok(0);
        }
        for item in rest {
            let name = match item {
                DeclItem::Word(w) => w.as_str(),
                DeclItem::Assign(a) => a.name.as_str(),
            };
            match shell.vars.get(name) {
                Some(var) => {
                    let line = match kind {
                        DeclKind::Export => format_export_line(name, var),
                        DeclKind::Readonly => format_readonly_line(name, var),
                        DeclKind::Local | DeclKind::Declare => format_declare_line(name, var),
                    };
                    if write_line(shell, builtin, &line).is_err() {
                        return Ok(1);
                    }
                }
                None => {
                    shell.error(&format!("{builtin}: {name}: not found"));
                    status = 1;
                }
            }
        }
        return Ok(status);
    }

    // Declaration and assignment mode.
    let make_local = kind == DeclKind::Local
        || (kind == DeclKind::Declare && shell.function_depth > 0 && !global_mode);
    let mut status = 0;

    for item in rest {
        match item {
            DeclItem::Assign(assign) => {
                if !is_name(&assign.name) {
                    shell.error(&format!(
                        "{builtin}: `{}': not a valid identifier",
                        assign.name
                    ));
                    status = 1;
                    continue;
                }
                if make_local && let Err(msg) = shell.vars.make_local(&assign.name) {
                    shell.error(&format!("{builtin}: {msg}"));
                    status = 1;
                    continue;
                }
                apply_ast_assign(shell, assign)?;
                if set_array {
                    ensure_array(shell, &assign.name)?;
                }
                if set_export {
                    shell.vars.set_exported(&assign.name, true);
                } else if unexport {
                    shell.vars.set_exported(&assign.name, false);
                }
                if set_readonly {
                    shell.vars.set_readonly(&assign.name);
                }
            }
            DeclItem::Word(word) => {
                if let Some(parsed) = split_word_assign(word) {
                    if !is_name(parsed.name) {
                        shell.error(&format!("{builtin}: `{word}': not a valid identifier"));
                        status = 1;
                        continue;
                    }
                    if make_local && let Err(msg) = shell.vars.make_local(parsed.name) {
                        shell.error(&format!("{builtin}: {msg}"));
                        status = 1;
                        continue;
                    }
                    apply_word_assign(shell, &parsed)?;
                    if set_array {
                        ensure_array(shell, parsed.name)?;
                    }
                    if set_export {
                        shell.vars.set_exported(parsed.name, true);
                    } else if unexport {
                        shell.vars.set_exported(parsed.name, false);
                    }
                    if set_readonly {
                        shell.vars.set_readonly(parsed.name);
                    }
                } else {
                    if !is_name(word) {
                        shell.error(&format!("{builtin}: `{word}': not a valid identifier"));
                        status = 1;
                        continue;
                    }
                    if make_local && let Err(msg) = shell.vars.make_local(word) {
                        shell.error(&format!("{builtin}: {msg}"));
                        status = 1;
                        continue;
                    }
                    if set_array {
                        ensure_array(shell, word)?;
                    }
                    if set_export {
                        shell.vars.set_exported(word, true);
                    } else if unexport {
                        shell.vars.set_exported(word, false);
                    }
                    if set_readonly {
                        shell.vars.set_readonly(word);
                    }
                }
            }
        }
    }

    Ok(status)
}

fn decl_kind(name: &str) -> Option<DeclKind> {
    match name {
        "export" => Some(DeclKind::Export),
        "readonly" => Some(DeclKind::Readonly),
        "local" => Some(DeclKind::Local),
        "declare" | "typeset" => Some(DeclKind::Declare),
        _ => None,
    }
}

/// Dispatch declaration builtins from raw parsed `Arg` entries.
pub fn dispatch_declaration(shell: &mut Shell, name: &str, args: &[Arg]) -> Option<Exec<i32>> {
    let kind = decl_kind(name)?;
    Some((|| {
        let items = expand_decl_args(shell, args)?;
        run_declaration(shell, name, kind, &items)
    })())
}

/// Dispatch declaration builtins from already-expanded string arguments.
pub fn dispatch_declaration_words(shell: &mut Shell, name: &str, args: &[String]) -> Exec<i32> {
    let Some(kind) = decl_kind(name) else {
        return Ok(1);
    };
    let items: Vec<DeclItem<'_>> = args.iter().cloned().map(DeclItem::Word).collect();
    run_declaration(shell, name, kind, &items)
}

/// `unset [-v | -f | -n] [name ...]`
pub fn unset(shell: &mut Shell, args: &[String]) -> Exec<i32> {
    let mut vars_only = false;
    let mut funcs_only = false;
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
                'v' | 'n' => vars_only = true,
                'f' => funcs_only = true,
                _ => {
                    shell.error(&format!("unset: -{ch}: invalid option"));
                    return Ok(2);
                }
            }
        }
        idx += 1;
    }

    if vars_only && funcs_only {
        shell.error("unset: cannot simultaneously unset a function and a variable");
        return Ok(1);
    }

    let mut status = 0;
    for arg in &args[idx..] {
        if funcs_only {
            shell.functions.remove(arg);
            continue;
        }
        // Check array element syntax `name[expr]`.
        if let Some((base, rest)) = arg.split_once('[')
            && let Some(inner) = rest.strip_suffix(']')
            && is_name(base)
        {
            let res = if inner == "@" || inner == "*" {
                shell.vars.unset(base)
            } else {
                let index = shell.arithmetic_text(inner)?;
                shell.vars.unset_element(base, index)
            };
            if let Err(msg) = res {
                shell.error(&format!("unset: {msg}"));
                status = 1;
            }
            continue;
        }
        if !is_name(arg) {
            shell.error(&format!("unset: `{arg}': not a valid identifier"));
            status = 1;
            continue;
        }
        let had_var = shell.vars.get(arg).is_some();
        if let Err(msg) = shell.vars.unset(arg) {
            shell.error(&format!("unset: {msg}"));
            status = 1;
            continue;
        }
        // Without `-v`, POSIX `unset` falls back to functions if no variable existed.
        if !vars_only && !had_var {
            shell.functions.remove(arg);
        }
    }

    Ok(status)
}

fn find_set_short(ch: char) -> Option<Opt> {
    SET_OPTIONS
        .iter()
        .find_map(|&(_, letter, opt)| (letter == Some(ch)).then_some(opt))
}

fn find_set_long(name: &str) -> Option<Opt> {
    SET_OPTIONS
        .iter()
        .find_map(|&(opt_name, _, opt)| (opt_name == name).then_some(opt))
}

/// `set [-- | -] [(-|+)abCefmnuvx] [(-|+)o [option]] [arg ...]`
pub fn set(shell: &mut Shell, args: &[String]) -> Exec<i32> {
    if args.is_empty() {
        let lines: Vec<String> = shell
            .vars
            .iter()
            .filter_map(|(name, var)| {
                let val = format_var_value(&var.value)?;
                Some(format!("{name}={val}"))
            })
            .collect();
        for line in lines {
            if write_line(shell, "set", &line).is_err() {
                return Ok(1);
            }
        }
        return Ok(0);
    }

    let mut idx = 0;
    let mut set_params = false;

    while idx < args.len() {
        let arg = &args[idx];
        if arg == "--" {
            idx += 1;
            set_params = true;
            break;
        }
        if arg == "-" {
            shell.opts.set(Opt::Xtrace, false);
            shell.opts.set(Opt::Verbose, false);
            idx += 1;
            if idx < args.len() {
                set_params = true;
            }
            break;
        }
        if arg == "+" {
            idx += 1;
            continue;
        }
        let Some(prefix) = arg.chars().next().filter(|&c| c == '-' || c == '+') else {
            set_params = true;
            break;
        };
        let enable = prefix == '-';
        let mut chars = arg[1..].chars();
        idx += 1;
        while let Some(ch) = chars.next() {
            if ch == 'o' {
                let rest = chars.as_str();
                if !rest.is_empty() {
                    match find_set_long(rest) {
                        Some(opt) => shell.opts.set(opt, enable),
                        None => {
                            shell.error(&format!("set: {rest}: invalid option name"));
                            return Ok(2);
                        }
                    }
                    break;
                }
                if let Some(opt_name) = args.get(idx) {
                    idx += 1;
                    match find_set_long(opt_name) {
                        Some(opt) => shell.opts.set(opt, enable),
                        None => {
                            shell.error(&format!("set: {opt_name}: invalid option name"));
                            return Ok(2);
                        }
                    }
                } else {
                    for &(name, _, opt) in SET_OPTIONS {
                        let on = shell.option(opt);
                        let line = if enable {
                            format!("{name:<16}{}", if on { "on" } else { "off" })
                        } else {
                            format!("set {}o {name}", if on { '-' } else { '+' })
                        };
                        if write_line(shell, "set", &line).is_err() {
                            return Ok(1);
                        }
                    }
                }
                break;
            }
            match find_set_short(ch) {
                Some(opt) => shell.opts.set(opt, enable),
                None => {
                    shell.error(&format!("set: {prefix}{ch}: invalid option"));
                    return Ok(2);
                }
            }
        }
    }

    if set_params {
        shell.params = args[idx..].to_vec();
    }
    Ok(0)
}

/// `shopt [-pqsu] [-o] [optname ...]`
pub fn shopt(shell: &mut Shell, args: &[String]) -> Exec<i32> {
    let mut set_flag = false;
    let mut unset_flag = false;
    let mut quiet = false;
    let mut print_reusable = false;
    let mut use_set_opts = false;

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
                's' => set_flag = true,
                'u' => unset_flag = true,
                'q' => quiet = true,
                'p' => print_reusable = true,
                'o' => use_set_opts = true,
                _ => {
                    shell.error(&format!("shopt: -{ch}: invalid option"));
                    return Ok(2);
                }
            }
        }
        idx += 1;
    }

    if set_flag && unset_flag {
        shell.error("shopt: cannot set and unset shell options simultaneously");
        return Ok(1);
    }

    let lookup = |name: &str| -> Option<Opt> {
        if use_set_opts {
            find_set_long(name)
        } else {
            SHOPT_OPTIONS
                .iter()
                .find_map(|&(opt_name, opt)| (opt_name == name).then_some(opt))
        }
    };

    let format_opt = |name: &str, on: bool| -> String {
        if print_reusable {
            if use_set_opts {
                format!("set {}o {name}", if on { '-' } else { '+' })
            } else {
                format!("shopt -{} {name}", if on { 's' } else { 'u' })
            }
        } else {
            format!("{name:<16}{}", if on { "on" } else { "off" })
        }
    };

    let names = &args[idx..];
    if names.is_empty() {
        let all: Vec<(&str, Opt)> = if use_set_opts {
            SET_OPTIONS.iter().map(|&(n, _, o)| (n, o)).collect()
        } else {
            SHOPT_OPTIONS.to_vec()
        };
        for (name, opt) in all {
            let on = shell.option(opt);
            if (set_flag && !on) || (unset_flag && on) {
                continue;
            }
            if !quiet && write_line(shell, "shopt", &format_opt(name, on)).is_err() {
                return Ok(1);
            }
        }
        return Ok(0);
    }

    let mut status = 0;
    for name in names {
        let Some(opt) = lookup(name) else {
            shell.error(&format!("shopt: {name}: invalid shell option name"));
            status = 1;
            continue;
        };
        if set_flag {
            shell.opts.set(opt, true);
        } else if unset_flag {
            shell.opts.set(opt, false);
        } else {
            let on = shell.option(opt);
            if !on {
                status = 1;
            }
            if !quiet && write_line(shell, "shopt", &format_opt(name, on)).is_err() {
                return Ok(1);
            }
        }
    }
    Ok(status)
}

/// `shift [n]`
pub fn shift(shell: &mut Shell, args: &[String]) -> Exec<i32> {
    if args.len() > 1 {
        shell.error("shift: too many arguments");
        return Ok(1);
    }
    let count = match args.first() {
        None => 1usize,
        Some(s) => match parse_i64(s) {
            Some(n) if n >= 0 => n as usize,
            _ => {
                shell.error(&format!("shift: {s}: numeric argument required"));
                return Ok(2);
            }
        },
    };
    if count > shell.params.len() {
        return Ok(1);
    }
    shell.params.drain(..count);
    Ok(0)
}

/// `getopts optstring name [arg ...]`
pub fn getopts(shell: &mut Shell, args: &[String]) -> Exec<i32> {
    let mut idx = 0;
    if args.first().map(String::as_str) == Some("--") {
        idx = 1;
    }
    let rest = &args[idx..];
    if rest.len() < 2 {
        shell.error("getopts: usage: getopts optstring name [arg ...]");
        return Ok(2);
    }
    let optstring = &rest[0];
    let var_name = &rest[1];
    if !is_name(var_name) {
        shell.error(&format!("getopts: `{var_name}': not a valid identifier"));
        return Ok(2);
    }

    let silent = optstring.starts_with(':');
    let spec = if silent { &optstring[1..] } else { optstring };
    let params: Vec<String> = if rest.len() > 2 {
        rest[2..].to_vec()
    } else {
        shell.params.clone()
    };

    let optind = shell
        .vars
        .value("OPTIND")
        .and_then(parse_i64)
        .filter(|&v| v >= 1)
        .unwrap_or(1) as usize;

    let arg_idx = optind - 1;
    let Some(cur) = params.get(arg_idx) else {
        shell.set_var(var_name, "?".into())?;
        let _ = shell.vars.unset("OPTARG");
        return Ok(1);
    };

    if cur == "--" {
        shell.set_var("OPTIND", (optind + 1).to_string())?;
        shell.set_var(var_name, "?".into())?;
        let _ = shell.vars.unset("OPTARG");
        return Ok(1);
    }
    if !cur.starts_with('-') || cur == "-" {
        shell.set_var(var_name, "?".into())?;
        let _ = shell.vars.unset("OPTARG");
        return Ok(1);
    }

    let chars: Vec<char> = cur[1..].chars().collect();
    let offset = shell.getopts_offset;
    let Some(&ch) = chars.get(offset) else {
        shell.set_var("OPTIND", (optind + 1).to_string())?;
        shell.set_var(var_name, "?".into())?;
        return Ok(1);
    };

    let next_offset = offset + 1;
    let advance_word = |shell: &mut Shell, to: usize| -> Exec<()> {
        shell.set_var("OPTIND", to.to_string())?;
        shell.getopts_offset = 0;
        Ok(())
    };

    // Find `ch` in `spec`.
    let spec_chars: Vec<char> = spec.chars().collect();
    let mut found_pos = None;
    for (i, &sc) in spec_chars.iter().enumerate() {
        if sc == ch && sc != ':' {
            found_pos = Some(i);
            break;
        }
    }

    let Some(pos) = found_pos else {
        if next_offset >= chars.len() {
            advance_word(shell, optind + 1)?;
        } else {
            shell.getopts_offset = next_offset;
        }
        shell.set_var(var_name, "?".into())?;
        if silent {
            shell.set_var("OPTARG", ch.to_string())?;
        } else {
            let _ = shell.vars.unset("OPTARG");
            shell.error(&format!("getopts: illegal option -- {ch}"));
        }
        return Ok(0);
    };

    let takes_arg = spec_chars.get(pos + 1) == Some(&':');
    if !takes_arg {
        if next_offset >= chars.len() {
            advance_word(shell, optind + 1)?;
        } else {
            shell.getopts_offset = next_offset;
        }
        shell.set_var(var_name, ch.to_string())?;
        let _ = shell.vars.unset("OPTARG");
        return Ok(0);
    }

    // Option requires an argument.
    if next_offset < chars.len() {
        let value: String = chars[next_offset..].iter().collect();
        advance_word(shell, optind + 1)?;
        shell.set_var(var_name, ch.to_string())?;
        shell.set_var("OPTARG", value)?;
        return Ok(0);
    }

    if let Some(next_arg) = params.get(arg_idx + 1) {
        advance_word(shell, optind + 2)?;
        shell.set_var(var_name, ch.to_string())?;
        shell.set_var("OPTARG", next_arg.clone())?;
        return Ok(0);
    }

    // Missing required argument.
    advance_word(shell, optind + 1)?;
    if silent {
        shell.set_var(var_name, ":".into())?;
        shell.set_var("OPTARG", ch.to_string())?;
    } else {
        shell.set_var(var_name, "?".into())?;
        let _ = shell.vars.unset("OPTARG");
        shell.error(&format!("getopts: option requires an argument -- {ch}"));
    }
    Ok(0)
}

/// `let arg [arg ...]`
pub fn let_cmd(shell: &mut Shell, args: &[String]) -> Exec<i32> {
    if args.is_empty() {
        shell.error("let: expression expected");
        return Ok(1);
    }
    let mut last = 0i64;
    for expr in args {
        last = shell.arithmetic_text(expr)?;
    }
    Ok(if last == 0 { 1 } else { 0 })
}
