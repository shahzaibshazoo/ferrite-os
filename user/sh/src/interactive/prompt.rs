//! Prompt formatting for `PS1` and `PS2` with escape sequences and visible
//! width accounting.

use fe_ulib::prelude::*;
use fe_ulib::{fs, path, process, sys, time};
use fe_util::config::Config;
use fe_util::datetime::DateTime;
use fe_util::text::width::char_width;
use fe_util::tz::TimeZone;

use crate::shell::Shell;

/// Formatted prompt text split into static prefix lines and the final active
/// editing line together with its terminal column width.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderedPrompt {
    /// Complete rendered prompt text with `\[` and `\]` removed.
    pub text: String,
    /// Leading lines up to and including the last `\n`, printed once.
    pub prefix_lines: String,
    /// Final prompt line placed immediately before the edit buffer.
    pub last_line: String,
    /// Visible column width of `last_line`.
    pub last_line_width: usize,
}

/// Default restrained prompt showing user, host, working directory, and any
/// non-zero exit status.
pub fn default_ps1(status: i32) -> String {
    if status == 0 {
        r"\[\e[32m\]\u@\h\[\e[0m\]:\[\e[36m\]\w\[\e[0m\]\$ ".into()
    } else {
        format!(r"\[\e[31m\][{status}]\[\e[0m\] \[\e[32m\]\u@\h\[\e[0m\]:\[\e[36m\]\w\[\e[0m\]\$ ")
    }
}

/// Default continuation prompt for incomplete multiline commands.
pub fn default_ps2() -> &'static str {
    "> "
}

/// Expand prompt escape sequences in `ps` (`PS1` or `PS2`).
pub fn format_prompt(shell: &mut Shell, ps: &str) -> Result<String, String> {
    Ok(render_prompt(shell, ps)?.text)
}

/// Expand prompt escape sequences and measure the visible width of the final
/// line, respecting `\[`..`\]` non-printing markers and ANSI escapes.
pub fn render_prompt(shell: &mut Shell, ps: &str) -> Result<RenderedPrompt, String> {
    let mut text = String::with_capacity(ps.len() + 32);
    let mut last_line_width: usize = 0;
    let mut in_nonprinting = false;

    let mut chars = ps.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            let Some(esc) = chars.next() else {
                push_measured(&mut text, "\\", in_nonprinting, &mut last_line_width);
                break;
            };
            match esc {
                '[' => in_nonprinting = true,
                ']' => in_nonprinting = false,
                '\\' => push_measured(&mut text, "\\", in_nonprinting, &mut last_line_width),
                'a' => text.push('\x07'),
                'e' => text.push('\x1b'),
                'n' => {
                    text.push('\n');
                    last_line_width = 0;
                }
                'r' => {
                    text.push('\r');
                    last_line_width = 0;
                }
                'u' => {
                    let user = resolve_user(shell);
                    push_measured(&mut text, &user, in_nonprinting, &mut last_line_width);
                }
                'h' => {
                    let host = resolve_host(shell);
                    let short = host.split('.').next().unwrap_or(&host);
                    push_measured(&mut text, short, in_nonprinting, &mut last_line_width);
                }
                'H' => {
                    let host = resolve_host(shell);
                    push_measured(&mut text, &host, in_nonprinting, &mut last_line_width);
                }
                'w' => {
                    let wd = abbreviated_pwd(shell);
                    push_measured(&mut text, &wd, in_nonprinting, &mut last_line_width);
                }
                'W' => {
                    let wd = abbreviated_pwd(shell);
                    let base = if wd == "/" || wd == "~" {
                        wd.as_str()
                    } else {
                        path::file_name(&wd).unwrap_or(&wd)
                    };
                    push_measured(&mut text, base, in_nonprinting, &mut last_line_width);
                }
                '$' => {
                    let sigil = if is_root(shell) { "#" } else { "$" };
                    push_measured(&mut text, sigil, in_nonprinting, &mut last_line_width);
                }
                's' => {
                    let name = path::file_name(&shell.name).unwrap_or(&shell.name);
                    push_measured(&mut text, name, in_nonprinting, &mut last_line_width);
                }
                'v' => push_measured(&mut text, "0.1", in_nonprinting, &mut last_line_width),
                'V' => push_measured(&mut text, "0.1.0", in_nonprinting, &mut last_line_width),
                't' => {
                    let s = local_now(shell).format("%H:%M:%S");
                    push_measured(&mut text, &s, in_nonprinting, &mut last_line_width);
                }
                'T' => {
                    let s = local_now(shell).format("%I:%M:%S");
                    push_measured(&mut text, &s, in_nonprinting, &mut last_line_width);
                }
                '@' => {
                    let s = local_now(shell).format("%I:%M %p");
                    push_measured(&mut text, &s, in_nonprinting, &mut last_line_width);
                }
                'A' => {
                    let s = local_now(shell).format("%H:%M");
                    push_measured(&mut text, &s, in_nonprinting, &mut last_line_width);
                }
                'd' => {
                    let s = local_now(shell).format("%a %b %d");
                    push_measured(&mut text, &s, in_nonprinting, &mut last_line_width);
                }
                'D' => {
                    if chars.peek() == Some(&'{') {
                        chars.next();
                        let mut fmt = String::new();
                        for c in chars.by_ref() {
                            if c == '}' {
                                break;
                            }
                            fmt.push(c);
                        }
                        let pattern = if fmt.is_empty() { "%Y-%m-%d" } else { &fmt };
                        let s = local_now(shell).format(pattern);
                        push_measured(&mut text, &s, in_nonprinting, &mut last_line_width);
                    } else {
                        push_measured(&mut text, "\\D", in_nonprinting, &mut last_line_width);
                    }
                }
                '!' => {
                    let s = (shell.history.len() + 1).to_string();
                    push_measured(&mut text, &s, in_nonprinting, &mut last_line_width);
                }
                '#' => {
                    let s = (shell.line + 1).to_string();
                    push_measured(&mut text, &s, in_nonprinting, &mut last_line_width);
                }
                '0'..='7' => {
                    let mut val = esc as u32 - '0' as u32;
                    for _ in 0..2 {
                        let Some(&next) = chars.peek() else {
                            break;
                        };
                        if ('0'..='7').contains(&next) {
                            chars.next();
                            val = val * 8 + (next as u32 - '0' as u32);
                        } else {
                            break;
                        }
                    }
                    if let Some(decoded) = char::from_u32(val) {
                        let mut buf = [0u8; 4];
                        let s = decoded.encode_utf8(&mut buf);
                        push_measured(&mut text, s, in_nonprinting, &mut last_line_width);
                    }
                }
                other => {
                    let mut lit = String::from("\\");
                    lit.push(other);
                    push_measured(&mut text, &lit, in_nonprinting, &mut last_line_width);
                }
            }
            continue;
        }

        if ch == '$' && chars.peek() == Some(&'?') {
            chars.next();
            let s = shell.status.to_string();
            push_measured(&mut text, &s, in_nonprinting, &mut last_line_width);
            continue;
        }

        let mut buf = [0u8; 4];
        let s = ch.encode_utf8(&mut buf);
        push_measured(&mut text, s, in_nonprinting, &mut last_line_width);
    }

    let (prefix_lines, last_line) = match text.rfind('\n') {
        Some(idx) => (text[..=idx].to_owned(), text[idx + 1..].to_owned()),
        None => (String::new(), text.clone()),
    };

    // If the prompt author embedded ANSI CSI/OSC sequences without `\[...\]`,
    // measure them cleanly as zero width too.
    let measured_last = visible_width(&last_line);
    let final_width = last_line_width.min(measured_last);

    Ok(RenderedPrompt {
        text,
        prefix_lines,
        last_line,
        last_line_width: final_width,
    })
}

fn push_measured(out: &mut String, piece: &str, nonprinting: bool, width: &mut usize) {
    out.push_str(piece);
    if nonprinting {
        return;
    }
    for ch in piece.chars() {
        match ch {
            '\n' | '\r' => *width = 0,
            _ => *width += char_width(ch),
        }
    }
}

/// Measure terminal display columns of `s`, ignoring ANSI CSI and OSC escape
/// sequences.
pub fn visible_width(s: &str) -> usize {
    let mut width = 0usize;
    let mut chars = s.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' {
            match chars.peek().copied() {
                Some('[') => {
                    chars.next();
                    for c in chars.by_ref() {
                        if ('\x40'..='\x7e').contains(&c) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    chars.next();
                    while let Some(c) = chars.next() {
                        if c == '\x07' {
                            break;
                        }
                        if c == '\x1b' && chars.peek() == Some(&'\\') {
                            chars.next();
                            break;
                        }
                    }
                }
                Some(_) => {
                    chars.next();
                }
                None => {}
            }
            continue;
        }
        width += char_width(ch);
    }
    width
}

fn resolve_user(shell: &Shell) -> String {
    if let Some(u) = shell.vars.value("USER").filter(|s| !s.is_empty()) {
        return u.into();
    }
    if let Some(u) = shell.vars.value("LOGNAME").filter(|s| !s.is_empty()) {
        return u.into();
    }
    let uid = process::getuid();
    if let Ok(passwd) = fs::read_to_string("/etc/passwd") {
        let uid_str = uid.to_string();
        for line in passwd.lines() {
            let mut fields = line.split(':');
            let Some(name) = fields.next() else {
                continue;
            };
            let _pw = fields.next();
            if fields.next() == Some(uid_str.as_str()) && !name.is_empty() {
                return name.into();
            }
        }
    }
    uid.to_string()
}

fn resolve_host(shell: &Shell) -> String {
    if let Some(h) = shell.vars.value("HOSTNAME").filter(|s| !s.is_empty()) {
        return h.into();
    }
    sys::hostname().unwrap_or_else(|_| "ferrite".into())
}

fn abbreviated_pwd(shell: &Shell) -> String {
    let pwd = shell.pwd();
    let home = shell.home();
    if home != "/" && !home.is_empty() {
        let home_trimmed = home.trim_end_matches('/');
        if !home_trimmed.is_empty() {
            if pwd == home_trimmed {
                return "~".into();
            }
            if let Some(rest) = pwd.strip_prefix(home_trimmed)
                && rest.starts_with('/')
            {
                return format!("~{rest}");
            }
        }
    }
    pwd
}

fn is_root(shell: &Shell) -> bool {
    if let Some(euid) = shell.vars.value("EUID") {
        return euid == "0";
    }
    process::getuid() == 0
}

fn resolve_timezone(shell: &Shell) -> TimeZone {
    if let Some(tz) = shell.vars.value("TZ").filter(|s| !s.is_empty()) {
        let tz = tz.strip_prefix(':').unwrap_or(tz);
        if let Some(found) = TimeZone::find(tz).or_else(|| TimeZone::from_posix(tz)) {
            return found;
        }
    }
    if let Ok(text) = fs::read_to_string("/etc/ferrite.conf") {
        let cfg = Config::parse(&text);
        if let Some(tz) = cfg.get("timezone")
            && let Some(found) = TimeZone::find(tz).or_else(|| TimeZone::from_posix(tz))
        {
            return found;
        }
    }
    TimeZone::utc()
}

fn local_now(shell: &Shell) -> DateTime {
    let now = time::SystemTime::now().unix_nanos();
    let tz = resolve_timezone(shell);
    tz.to_local_nanos(now).datetime
}
