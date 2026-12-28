//! Tab completion for commands, file paths, variables, builtin options, and
//! hostnames.

use alloc::collections::BTreeMap;
use fe_ulib::prelude::*;
use fe_ulib::{fs, path};

use crate::builtins;
use crate::parse;
use crate::shell::Shell;

/// Category of a completion candidate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CandidateKind {
    Command,
    Builtin,
    Keyword,
    Function,
    Alias,
    File,
    Directory,
    Variable,
    Option,
    Host,
}

/// Active quote context around the word being completed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuoteMode {
    None,
    Single,
    Double,
}

/// One completion candidate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    /// Text inserted into the buffer in place of `[replace_start..replace_end]`.
    pub replacement: String,
    /// Compact label displayed in the interactive menu.
    pub display: String,
    /// True if a trailing space should be added when this is the sole match.
    pub append_space: bool,
    /// Semantic kind of candidate.
    pub kind: CandidateKind,
}

/// Result of computing completions at a cursor position.
#[derive(Debug, Clone)]
pub struct CompletionResult {
    /// Byte offset where replacement starts in the input line.
    pub replace_start: usize,
    /// Byte offset where replacement ends (the cursor position).
    pub replace_end: usize,
    /// Quote state active at the cursor.
    pub quote: QuoteMode,
    /// Sorted, deduplicated candidates.
    pub candidates: Vec<Candidate>,
}

/// Compute completions for `line` at byte index `cursor`.
pub fn complete(shell: &Shell, line: &str, cursor: usize) -> CompletionResult {
    let cursor = clamp_char_boundary(line, cursor);
    let ctx = analyze_context(line, cursor);

    // 1. Variable completion (`$VAR` or `${VAR`) when not single-quoted.
    if ctx.quote != QuoteMode::Single
        && let Some(var_res) = try_complete_variable(shell, line, ctx.word_start, cursor)
    {
        return var_res;
    }

    let raw_word = &line[ctx.word_start..cursor];
    let unescaped = unescape_word(raw_word, ctx.quote);

    // 2. Builtin option completion (`-x` / `--opt`) when in argument position.
    if !ctx.cmd_pos
        && !ctx.after_redir
        && ctx.quote == QuoteMode::None
        && unescaped.starts_with('-')
        && let Some(cmd) = ctx.cmd_name.as_deref()
    {
        let candidates = complete_builtin_options(cmd, &unescaped);
        if !candidates.is_empty() {
            return CompletionResult {
                replace_start: ctx.word_start,
                replace_end: cursor,
                quote: ctx.quote,
                candidates,
            };
        }
    }

    // 3. Command position completion (keywords, builtins, functions, aliases, PATH).
    if ctx.cmd_pos
        && !ctx.after_redir
        && !unescaped.contains('/')
        && !unescaped.starts_with('.')
        && !unescaped.starts_with('~')
    {
        let candidates = complete_commands(shell, &unescaped, ctx.quote);
        return CompletionResult {
            replace_start: ctx.word_start,
            replace_end: cursor,
            quote: ctx.quote,
            candidates,
        };
    }

    // 4. Hostname completion for network commands (`ssh`, `scp`, `ping`, ...).
    if !ctx.cmd_pos
        && !ctx.after_redir
        && let Some(cmd) = ctx.cmd_name.as_deref()
        && is_host_command(cmd)
        && !unescaped.starts_with('/')
        && !unescaped.starts_with("./")
        && !unescaped.starts_with("../")
        && !unescaped.starts_with("~/")
        && !unescaped.contains(':')
    {
        let host_candidates = complete_hosts(shell, &unescaped, ctx.quote);
        if !host_candidates.is_empty() && (cmd == "ssh" || cmd == "ping" || unescaped.contains('@'))
        {
            return CompletionResult {
                replace_start: ctx.word_start,
                replace_end: cursor,
                quote: ctx.quote,
                candidates: host_candidates,
            };
        }
    }

    // 5. File and directory path completion.
    let exec_only = ctx.cmd_pos && !ctx.after_redir;
    let candidates = complete_paths(shell, &unescaped, ctx.quote, exec_only);
    CompletionResult {
        replace_start: ctx.word_start,
        replace_end: cursor,
        quote: ctx.quote,
        candidates,
    }
}

/// Compute the longest UTF-8 character-aligned prefix shared by all candidate
/// replacements.
pub fn longest_common_prefix(candidates: &[Candidate]) -> String {
    let Some(first) = candidates.first() else {
        return String::new();
    };
    let mut prefix = first.replacement.clone();
    for cand in &candidates[1..] {
        let common_bytes = prefix
            .chars()
            .zip(cand.replacement.chars())
            .take_while(|(a, b)| a == b)
            .map(|(a, _)| a.len_utf8())
            .sum();
        prefix.truncate(common_bytes);
        if prefix.is_empty() {
            break;
        }
    }
    prefix
}

/// Escape `text` so it represents a single shell word in `quote` context.
pub fn escape_for_quote(text: &str, quote: QuoteMode) -> String {
    let mut out = String::with_capacity(text.len());
    match quote {
        QuoteMode::None => {
            for (idx, ch) in text.chars().enumerate() {
                if idx == 0 && ch == '~' {
                    out.push('~');
                    continue;
                }
                if needs_unquoted_escape(ch) {
                    out.push('\\');
                }
                out.push(ch);
            }
        }
        QuoteMode::Double => {
            for ch in text.chars() {
                if matches!(ch, '"' | '\\' | '$' | '`') {
                    out.push('\\');
                }
                out.push(ch);
            }
        }
        QuoteMode::Single => {
            for ch in text.chars() {
                if ch == '\'' {
                    out.push_str("'\\''");
                } else {
                    out.push(ch);
                }
            }
        }
    }
    out
}

fn needs_unquoted_escape(ch: char) -> bool {
    matches!(
        ch,
        ' ' | '\t'
            | '\n'
            | '\''
            | '"'
            | '\\'
            | ';'
            | '&'
            | '|'
            | '('
            | ')'
            | '<'
            | '>'
            | '$'
            | '`'
            | '*'
            | '?'
            | '['
            | ']'
            | '#'
            | '{'
            | '}'
            | '!'
    )
}

#[derive(Debug)]
struct WordContext {
    word_start: usize,
    quote: QuoteMode,
    cmd_pos: bool,
    after_redir: bool,
    cmd_name: Option<String>,
}

fn clamp_char_boundary(s: &str, mut idx: usize) -> usize {
    idx = idx.min(s.len());
    while idx > 0 && !s.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}

fn analyze_context(line: &str, cursor: usize) -> WordContext {
    let prefix = &line[..cursor];
    let bytes = prefix.as_bytes();
    let mut i = 0;
    let mut cmd_pos = true;
    let mut after_redir = false;
    let mut cmd_name: Option<String> = None;

    let mut word_start = cursor;
    let mut quote = QuoteMode::None;

    while i < bytes.len() {
        // Skip spaces/tabs
        if matches!(bytes[i], b' ' | b'\t' | b'\r') {
            while i < bytes.len() && matches!(bytes[i], b' ' | b'\t' | b'\r') {
                i += 1;
            }
            word_start = i;
            quote = QuoteMode::None;
            continue;
        }

        // Newline or control operators reset command position.
        if bytes[i] == b'\n' || matches!(bytes[i], b';' | b'|' | b'&' | b'(') {
            while i < bytes.len() && matches!(bytes[i], b'\n' | b';' | b'|' | b'&' | b'(') {
                i += 1;
            }
            cmd_pos = true;
            after_redir = false;
            cmd_name = None;
            word_start = i;
            quote = QuoteMode::None;
            continue;
        }

        if matches!(bytes[i], b'<' | b'>') {
            while i < bytes.len() && matches!(bytes[i], b'<' | b'>' | b'&' | b'-' | b'|') {
                i += 1;
            }
            after_redir = true;
            word_start = i;
            quote = QuoteMode::None;
            continue;
        }

        // Scan one word token.
        let tok_start = i;
        let mut tok_quote = QuoteMode::None;
        let mut unquoted_start = i;

        while i < bytes.len() {
            match tok_quote {
                QuoteMode::None => match bytes[i] {
                    b' ' | b'\t' | b'\r' | b'\n' | b';' | b'|' | b'&' | b'(' | b')' | b'<'
                    | b'>' => break,
                    b'\\' => {
                        i += 1;
                        if i < bytes.len() {
                            let len = prefix[i..].chars().next().map_or(1, char::len_utf8);
                            i += len;
                        }
                    }
                    b'\'' => {
                        tok_quote = QuoteMode::Single;
                        i += 1;
                        unquoted_start = i;
                    }
                    b'"' => {
                        tok_quote = QuoteMode::Double;
                        i += 1;
                        unquoted_start = i;
                    }
                    _ => {
                        let len = prefix[i..].chars().next().map_or(1, char::len_utf8);
                        i += len;
                    }
                },
                QuoteMode::Single => {
                    if bytes[i] == b'\'' {
                        tok_quote = QuoteMode::None;
                    }
                    i += 1;
                }
                QuoteMode::Double => match bytes[i] {
                    b'\\' => {
                        i += 1;
                        if i < bytes.len() {
                            let len = prefix[i..].chars().next().map_or(1, char::len_utf8);
                            i += len;
                        }
                    }
                    b'"' => {
                        tok_quote = QuoteMode::None;
                        i += 1;
                    }
                    _ => {
                        let len = prefix[i..].chars().next().map_or(1, char::len_utf8);
                        i += len;
                    }
                },
            }
        }

        if i == cursor {
            // Cursor is inside or right at the end of this token.
            word_start = if tok_quote == QuoteMode::None {
                tok_start
            } else {
                unquoted_start
            };
            quote = tok_quote;
            break;
        }

        // Completed token before the cursor.
        let tok = &prefix[tok_start..i];
        if after_redir {
            after_redir = false;
        } else if cmd_pos {
            if is_prefix_assignment(tok) {
                // Keep cmd_pos = true after VAR=value.
            } else if matches!(
                tok,
                "if" | "then" | "else" | "elif" | "do" | "while" | "until" | "time" | "!" | "{"
            ) {
                // Keep cmd_pos = true after compound command prefix keywords.
            } else {
                cmd_name = Some(unescape_word(tok, QuoteMode::None));
                cmd_pos = false;
            }
        }
        word_start = i;
        quote = QuoteMode::None;
    }

    WordContext {
        word_start,
        quote,
        cmd_pos,
        after_redir,
        cmd_name,
    }
}

fn is_prefix_assignment(tok: &str) -> bool {
    let Some(eq) = tok.find('=') else {
        return false;
    };
    let lhs = &tok[..eq];
    parse::is_name(lhs.strip_suffix('+').unwrap_or(lhs))
}

fn unescape_word(raw: &str, quote: QuoteMode) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    match quote {
        QuoteMode::Single => out.push_str(raw),
        QuoteMode::Double => {
            while let Some(ch) = chars.next() {
                if ch == '\\'
                    && let Some(next) = chars.next()
                {
                    if matches!(next, '"' | '\\' | '$' | '`') {
                        out.push(next);
                    } else {
                        out.push('\\');
                        out.push(next);
                    }
                } else {
                    out.push(ch);
                }
            }
        }
        QuoteMode::None => {
            let mut in_single = false;
            let mut in_double = false;
            while let Some(ch) = chars.next() {
                if in_single {
                    if ch == '\'' {
                        in_single = false;
                    } else {
                        out.push(ch);
                    }
                } else if in_double {
                    if ch == '"' {
                        in_double = false;
                    } else if ch == '\\'
                        && let Some(next) = chars.next()
                    {
                        if matches!(next, '"' | '\\' | '$' | '`') {
                            out.push(next);
                        } else {
                            out.push('\\');
                            out.push(next);
                        }
                    } else {
                        out.push(ch);
                    }
                } else if ch == '\'' {
                    in_single = true;
                } else if ch == '"' {
                    in_double = true;
                } else if ch == '\\'
                    && let Some(next) = chars.next()
                {
                    out.push(next);
                } else {
                    out.push(ch);
                }
            }
        }
    }
    out
}

fn try_complete_variable(
    shell: &Shell,
    line: &str,
    word_start: usize,
    cursor: usize,
) -> Option<CompletionResult> {
    let slice = &line[word_start..cursor];
    let dollar_rel = slice.rfind('$')?;
    // Ignore escaped `\$`.
    let backslashes = slice[..dollar_rel]
        .chars()
        .rev()
        .take_while(|&c| c == '\\')
        .count();
    if backslashes % 2 == 1 {
        return None;
    }

    let after = &slice[dollar_rel + 1..];
    let (braced, prefix) = if let Some(rest) = after.strip_prefix('{') {
        if rest.contains('}') {
            return None;
        }
        (true, rest)
    } else {
        (false, after)
    };

    if !prefix.is_empty() && !prefix.chars().all(parse::is_name_char) {
        return None;
    }

    let mut names: BTreeMap<String, ()> = BTreeMap::new();
    for name in shell.vars.names() {
        if name.starts_with(prefix) {
            names.insert(name.clone(), ());
        }
    }
    for &builtin_var in &[
        "ENV",
        "EUID",
        "HISTCONTROL",
        "HISTFILE",
        "HISTSIZE",
        "HOME",
        "HOSTNAME",
        "IFS",
        "LINENO",
        "OLDPWD",
        "OPTIND",
        "PATH",
        "PIPESTATUS",
        "PPID",
        "PS1",
        "PS2",
        "PS4",
        "PWD",
        "RANDOM",
        "SECONDS",
        "UID",
        "USER",
    ] {
        if builtin_var.starts_with(prefix) {
            names.insert(builtin_var.into(), ());
        }
    }

    let candidates = names
        .into_keys()
        .map(|name| {
            let replacement = if braced {
                format!("${{{name}}}")
            } else {
                format!("${name}")
            };
            Candidate {
                replacement,
                display: name,
                append_space: false,
                kind: CandidateKind::Variable,
            }
        })
        .collect();

    Some(CompletionResult {
        replace_start: word_start + dollar_rel,
        replace_end: cursor,
        quote: QuoteMode::None,
        candidates,
    })
}

fn complete_commands(shell: &Shell, prefix: &str, quote: QuoteMode) -> Vec<Candidate> {
    let mut map: BTreeMap<String, CandidateKind> = BTreeMap::new();

    for &kw in parse::KEYWORDS {
        if kw.starts_with(prefix) {
            map.insert(kw.into(), CandidateKind::Keyword);
        }
    }
    for &b in builtins::names() {
        if b.starts_with(prefix) {
            map.insert(b.into(), CandidateKind::Builtin);
        }
    }
    for f in shell.functions.keys() {
        if f.starts_with(prefix) {
            map.insert(f.clone(), CandidateKind::Function);
        }
    }
    for a in shell.aliases.keys() {
        if a.starts_with(prefix) {
            map.insert(a.clone(), CandidateKind::Alias);
        }
    }

    let path_var = shell.vars.value("PATH").unwrap_or("/bin");
    if !path_var.is_empty() {
        for dir in path_var.split(':') {
            let dir = if dir.is_empty() { "." } else { dir };
            let Ok(entries) = fs::read_dir(dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let name = entry.file_name();
                if !name.starts_with(prefix) || map.contains_key(&name) {
                    continue;
                }
                let full = path::join(dir, &name);
                if crate::interactive::highlight::is_executable_file(&full) {
                    map.insert(name, CandidateKind::Command);
                }
            }
        }
    }

    map.into_iter()
        .map(|(name, kind)| Candidate {
            replacement: escape_for_quote(&name, quote),
            display: name,
            append_space: true,
            kind,
        })
        .collect()
}

fn complete_builtin_options(cmd: &str, prefix: &str) -> Vec<Candidate> {
    let from_builtins = builtins::options_for(cmd);
    let opts: &[&str] = if !from_builtins.is_empty() {
        from_builtins
    } else {
        fallback_builtin_options(cmd)
    };

    let mut unique: BTreeMap<&str, ()> = BTreeMap::new();
    for &opt in opts {
        if opt.starts_with(prefix) {
            unique.insert(opt, ());
        }
    }

    unique
        .into_keys()
        .map(|opt| Candidate {
            replacement: opt.into(),
            display: opt.into(),
            append_space: true,
            kind: CandidateKind::Option,
        })
        .collect()
}

fn fallback_builtin_options(cmd: &str) -> &'static [&'static str] {
    match cmd {
        "cd" => &["-L", "-P"],
        "command" => &["-p", "-v", "-V"],
        "declare" | "typeset" => &["-a", "-f", "-g", "-p", "-r", "-x"],
        "echo" => &["-e", "-E", "-n"],
        "export" => &["-n", "-p"],
        "history" => &["-c", "-d", "-r", "-w"],
        "jobs" => &["-l", "-p", "-r", "-s"],
        "kill" => &["-l", "-s"],
        "printf" => &["-v"],
        "pwd" => &["-L", "-P"],
        "read" => &["-a", "-d", "-n", "-p", "-r", "-s", "-t", "-u"],
        "readonly" => &["-a", "-f", "-p"],
        "set" => &[
            "-a", "-b", "-C", "-e", "-f", "-m", "-n", "-o", "-u", "-v", "-x",
        ],
        "shopt" => &["-p", "-q", "-s", "-u"],
        "trap" => &["-l", "-p"],
        "type" => &["-a", "-f", "-p", "-P", "-t"],
        "umask" => &["-p", "-S"],
        "unalias" => &["-a"],
        "unset" => &["-f", "-v"],
        "wait" => &["-n"],
        "which" => &["-a"],
        _ => &[],
    }
}

fn is_host_command(cmd: &str) -> bool {
    matches!(cmd, "ssh" | "scp" | "sftp" | "ping" | "rsync")
}

fn complete_hosts(shell: &Shell, prefix: &str, quote: QuoteMode) -> Vec<Candidate> {
    let (user_part, host_prefix) = match prefix.find('@') {
        Some(idx) => (&prefix[..=idx], &prefix[idx + 1..]),
        None => ("", prefix),
    };

    let mut hosts: BTreeMap<String, ()> = BTreeMap::new();
    if let Some(h) = shell.vars.value("HOSTNAME").filter(|s| !s.is_empty())
        && h.starts_with(host_prefix)
    {
        hosts.insert(h.into(), ());
    }
    if let Ok(content) = fs::read_to_string("/etc/hosts") {
        for line in content.lines() {
            let line = line.split('#').next().unwrap_or("").trim();
            if line.is_empty() {
                continue;
            }
            for name in line.split_whitespace().skip(1) {
                if name.starts_with(host_prefix) {
                    hosts.insert(name.into(), ());
                }
            }
        }
    }

    hosts
        .into_keys()
        .map(|host| {
            let full = format!("{user_part}{host}");
            Candidate {
                replacement: escape_for_quote(&full, quote),
                display: host,
                append_space: true,
                kind: CandidateKind::Host,
            }
        })
        .collect()
}

fn complete_paths(
    shell: &Shell,
    prefix: &str,
    quote: QuoteMode,
    exec_only: bool,
) -> Vec<Candidate> {
    let (dir_display, dir_fs, name_prefix) = split_path_prefix(shell, prefix);
    let Ok(entries) = fs::read_dir(&dir_fs) else {
        return Vec::new();
    };

    let include_hidden = name_prefix.starts_with('.');
    let mut items: Vec<(String, bool)> = Vec::new();

    for entry in entries.flatten() {
        let name = entry.file_name();
        if !include_hidden && name.starts_with('.') {
            continue;
        }
        if !name.starts_with(name_prefix) {
            continue;
        }
        let full_fs = if dir_fs == "." {
            name.clone()
        } else {
            path::join(&dir_fs, &name)
        };
        let meta = fs::metadata(&full_fs).ok();
        let is_dir = meta.as_ref().is_some_and(|m| m.is_dir());
        if exec_only && !is_dir {
            let is_exec = meta
                .as_ref()
                .is_some_and(|m| m.is_file() && m.mode() & 0o111 != 0);
            if !is_exec {
                continue;
            }
        }
        items.push((name, is_dir));
    }

    items.sort_by(|a, b| a.0.cmp(&b.0));

    items
        .into_iter()
        .map(|(name, is_dir)| {
            let mut raw_full = String::with_capacity(dir_display.len() + name.len() + 1);
            raw_full.push_str(&dir_display);
            raw_full.push_str(&name);
            if is_dir {
                raw_full.push('/');
            }
            let display = if is_dir { format!("{name}/") } else { name };
            Candidate {
                replacement: escape_for_quote(&raw_full, quote),
                display,
                append_space: !is_dir,
                kind: if is_dir {
                    CandidateKind::Directory
                } else {
                    CandidateKind::File
                },
            }
        })
        .collect()
}

fn split_path_prefix<'a>(shell: &Shell, prefix: &'a str) -> (String, String, &'a str) {
    if prefix == "~" {
        return ("~/".into(), shell.home(), "");
    }
    if let Some(rest) = prefix.strip_prefix("~/") {
        let home = shell.home();
        return match rest.rfind('/') {
            Some(slash) => {
                let sub = &rest[..=slash];
                let dir_display = format!("~/{sub}");
                let dir_fs = path::join(&home, sub.trim_end_matches('/'));
                (dir_display, dir_fs, &rest[slash + 1..])
            }
            None => ("~/".into(), home, rest),
        };
    }

    match prefix.rfind('/') {
        Some(slash) => {
            let dir_display = prefix[..=slash].to_owned();
            let dir_fs = if slash == 0 {
                "/".into()
            } else {
                prefix[..slash].to_owned()
            };
            (dir_display, dir_fs, &prefix[slash + 1..])
        }
        None => (String::new(), ".".into(), prefix),
    }
}
