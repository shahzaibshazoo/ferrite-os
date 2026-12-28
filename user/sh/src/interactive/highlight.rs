//! Restrained ANSI syntax highlighting for interactive shell input.

use fe_ulib::prelude::*;
use fe_ulib::{fs, path};

use crate::builtins;
use crate::parse;
use crate::shell::Shell;

/// ANSI SGR color sequences (restrained palette).
pub const RESET: &str = "\x1b[0m";
pub const COLOR_KEYWORD: &str = "\x1b[1;34m";
pub const COLOR_BUILTIN: &str = "\x1b[36m";
pub const COLOR_COMMAND: &str = "\x1b[32m";
pub const COLOR_ERROR: &str = "\x1b[31m";
pub const COLOR_STRING: &str = "\x1b[33m";
pub const COLOR_VARIABLE: &str = "\x1b[35m";
pub const COLOR_OPERATOR: &str = "\x1b[1m";
pub const COLOR_REDIR: &str = "\x1b[34m";
pub const COLOR_COMMENT: &str = "\x1b[2;37m";

/// Highlight shell source text with ANSI SGR color escapes.
///
/// Every non-escape byte of `input` is preserved verbatim in the returned
/// string.
pub fn highlight(shell: &Shell, input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 32);
    highlight_segment(shell, input, &mut out);
    out
}

fn emit(out: &mut String, color: &str, text: &str) {
    if text.is_empty() {
        return;
    }
    if color.is_empty() {
        out.push_str(text);
    } else {
        out.push_str(color);
        out.push_str(text);
        out.push_str(RESET);
    }
}

fn highlight_segment(shell: &Shell, input: &str, out: &mut String) {
    let bytes = input.as_bytes();
    let mut i = 0;
    let mut cmd_pos = true;
    let mut expect_in_keyword = false;

    while i < bytes.len() {
        let b = bytes[i];

        // Whitespace
        if b == b' ' || b == b'\t' || b == b'\r' {
            let start = i;
            while i < bytes.len() && matches!(bytes[i], b' ' | b'\t' | b'\r') {
                i += 1;
            }
            out.push_str(&input[start..i]);
            continue;
        }
        if b == b'\n' {
            out.push('\n');
            i += 1;
            cmd_pos = true;
            expect_in_keyword = false;
            continue;
        }

        // Comment starts at a word boundary.
        if b == b'#' {
            let start = i;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            emit(out, COLOR_COMMENT, &input[start..i]);
            continue;
        }

        // Redirections with optional leading fd digits (e.g. 2>&1, 1>>file).
        if let Some(end) = match_redirection(bytes, i) {
            emit(out, COLOR_REDIR, &input[i..end]);
            i = end;
            continue;
        }

        // Control and pipeline operators.
        if let Some((end, resets_cmd)) = match_operator(bytes, i) {
            emit(out, COLOR_OPERATOR, &input[i..end]);
            i = end;
            if resets_cmd {
                cmd_pos = true;
                expect_in_keyword = false;
            }
            continue;
        }

        // Parse a full shell word (handling quotes, escapes, and nested `$()`).
        let word_start = i;
        let word_end = scan_word_end(input, i);
        let word = &input[word_start..word_end];
        i = word_end;

        if expect_in_keyword && word == "in" {
            emit(out, COLOR_KEYWORD, word);
            expect_in_keyword = false;
            continue;
        }

        if cmd_pos {
            if let Some(eq_idx) = find_assignment_eq(word) {
                emit(out, COLOR_VARIABLE, &word[..eq_idx]);
                emit(out, COLOR_OPERATOR, "=");
                highlight_word_parts(shell, &word[eq_idx + 1..], out);
                // Prefix assignments keep command position for the next word.
                continue;
            }

            if is_plain_word(word) {
                if is_keyword(word) {
                    emit(out, COLOR_KEYWORD, word);
                    if matches!(word, "for" | "case") {
                        cmd_pos = false;
                        expect_in_keyword = true;
                    } else if !keeps_command_position(word) {
                        cmd_pos = false;
                    }
                } else if builtins::is_builtin(word) {
                    emit(out, COLOR_BUILTIN, word);
                    cmd_pos = false;
                } else if command_exists(shell, word) {
                    emit(out, COLOR_COMMAND, word);
                    cmd_pos = false;
                } else {
                    emit(out, COLOR_ERROR, word);
                    cmd_pos = false;
                }
                continue;
            }

            // Complex command word containing quotes or expansions.
            highlight_word_parts(shell, word, out);
            cmd_pos = false;
            continue;
        }

        if word == "]]" {
            emit(out, COLOR_KEYWORD, word);
            continue;
        }

        highlight_word_parts(shell, word, out);
    }
}

fn match_redirection(bytes: &[u8], start: usize) -> Option<usize> {
    let mut i = start;
    if bytes[i].is_ascii_digit() {
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        if i >= bytes.len() || !matches!(bytes[i], b'<' | b'>') {
            return None;
        }
    }
    if i >= bytes.len() {
        return None;
    }
    match bytes[i] {
        b'&' if bytes.get(i + 1) == Some(&b'>') => {
            if bytes.get(i + 2) == Some(&b'>') {
                Some(i + 3)
            } else {
                Some(i + 2)
            }
        }
        b'<' => {
            if bytes.get(i + 1) == Some(&b'<') {
                if matches!(bytes.get(i + 2), Some(b'<' | b'-')) {
                    Some(i + 3)
                } else {
                    Some(i + 2)
                }
            } else if matches!(bytes.get(i + 1), Some(b'&' | b'>')) {
                Some(i + 2)
            } else {
                Some(i + 1)
            }
        }
        b'>' => {
            if matches!(bytes.get(i + 1), Some(b'>' | b'&' | b'|')) {
                Some(i + 2)
            } else {
                Some(i + 1)
            }
        }
        _ => None,
    }
}

fn match_operator(bytes: &[u8], i: usize) -> Option<(usize, bool)> {
    let next = bytes.get(i + 1).copied();
    match bytes[i] {
        b'|' => {
            if matches!(next, Some(b'|' | b'&')) {
                Some((i + 2, true))
            } else {
                Some((i + 1, true))
            }
        }
        b'&' => {
            if next == Some(b'&') {
                Some((i + 2, true))
            } else {
                Some((i + 1, true))
            }
        }
        b';' => {
            if next == Some(b';') {
                if bytes.get(i + 2) == Some(&b'&') {
                    Some((i + 3, true))
                } else {
                    Some((i + 2, true))
                }
            } else if next == Some(b'&') {
                Some((i + 2, true))
            } else {
                Some((i + 1, true))
            }
        }
        b'(' => {
            if next == Some(b'(') {
                Some((i + 2, false))
            } else {
                Some((i + 1, true))
            }
        }
        b')' => {
            if next == Some(b')') {
                Some((i + 2, false))
            } else {
                Some((i + 1, false))
            }
        }
        _ => None,
    }
}

fn scan_word_end(input: &str, start: usize) -> usize {
    let bytes = input.as_bytes();
    let mut i = start;
    while i < bytes.len() {
        match bytes[i] {
            b' ' | b'\t' | b'\r' | b'\n' | b'|' | b'&' | b';' | b'<' | b'>' | b'(' | b')' => {
                break;
            }
            b'\\' => {
                i += 1;
                if i < bytes.len() {
                    let ch_len = input[i..].chars().next().map_or(1, char::len_utf8);
                    i += ch_len;
                }
            }
            b'\'' => {
                i = scan_single_quote(input, i);
            }
            b'"' => {
                i = scan_double_quote(input, i);
            }
            b'`' => {
                i = scan_backtick(input, i);
            }
            b'$' => {
                i = scan_dollar(input, i);
            }
            _ => {
                let ch_len = input[i..].chars().next().map_or(1, char::len_utf8);
                i += ch_len;
            }
        }
    }
    i
}

fn scan_single_quote(input: &str, start: usize) -> usize {
    let bytes = input.as_bytes();
    let mut i = start + 1;
    while i < bytes.len() {
        if bytes[i] == b'\'' {
            return i + 1;
        }
        i += 1;
    }
    bytes.len()
}

fn scan_ansi_quote(input: &str, start: usize) -> usize {
    let bytes = input.as_bytes();
    let mut i = start + 2; // skip `$'`
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            i += 2;
            continue;
        }
        if bytes[i] == b'\'' {
            return i + 1;
        }
        i += 1;
    }
    bytes.len()
}

fn scan_double_quote(input: &str, start: usize) -> usize {
    let bytes = input.as_bytes();
    let mut i = start + 1;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => {
                i += 1;
                if i < bytes.len() {
                    let ch_len = input[i..].chars().next().map_or(1, char::len_utf8);
                    i += ch_len;
                }
            }
            b'"' => return i + 1,
            b'$' if bytes.get(i + 1) == Some(&b'(') || bytes.get(i + 1) == Some(&b'{') => {
                i = scan_dollar(input, i);
            }
            _ => i += 1,
        }
    }
    bytes.len()
}

fn scan_backtick(input: &str, start: usize) -> usize {
    let bytes = input.as_bytes();
    let mut i = start + 1;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            i += 2;
            continue;
        }
        if bytes[i] == b'`' {
            return i + 1;
        }
        i += 1;
    }
    bytes.len()
}

fn scan_dollar(input: &str, start: usize) -> usize {
    let bytes = input.as_bytes();
    match bytes.get(start + 1).copied() {
        Some(b'\'') => scan_ansi_quote(input, start),
        Some(b'{') => {
            let mut i = start + 2;
            let mut depth = 1usize;
            while i < bytes.len() && depth > 0 {
                match bytes[i] {
                    b'\\' => i = (i + 2).min(bytes.len()),
                    b'\'' => i = scan_single_quote(input, i),
                    b'"' => i = scan_double_quote(input, i),
                    b'{' => {
                        depth += 1;
                        i += 1;
                    }
                    b'}' => {
                        depth -= 1;
                        i += 1;
                    }
                    _ => i += 1,
                }
            }
            i
        }
        Some(b'(') => {
            let mut i = start + 2;
            let mut depth = 1usize;
            while i < bytes.len() && depth > 0 {
                match bytes[i] {
                    b'\\' => i = (i + 2).min(bytes.len()),
                    b'\'' => i = scan_single_quote(input, i),
                    b'"' => i = scan_double_quote(input, i),
                    b'(' => {
                        depth += 1;
                        i += 1;
                    }
                    b')' => {
                        depth -= 1;
                        i += 1;
                    }
                    _ => i += 1,
                }
            }
            i
        }
        Some(b) if is_special_param(b) => start + 2,
        Some(b) if parse::is_name_start(b as char) => {
            let mut i = start + 2;
            while i < bytes.len() && parse::is_name_char(bytes[i] as char) {
                i += 1;
            }
            i
        }
        _ => start + 1,
    }
}

fn highlight_word_parts(shell: &Shell, word: &str, out: &mut String) {
    let bytes = word.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        match bytes[i] {
            b'\\' => {
                let start = i;
                i += 1;
                if i < bytes.len() {
                    let ch_len = word[i..].chars().next().map_or(1, char::len_utf8);
                    i += ch_len;
                }
                out.push_str(&word[start..i]);
            }
            b'\'' => {
                let end = scan_single_quote(word, i);
                let closed = end > i + 1 && bytes.get(end - 1) == Some(&b'\'');
                let color = if closed { COLOR_STRING } else { COLOR_ERROR };
                emit(out, color, &word[i..end]);
                i = end;
            }
            b'"' => {
                let end = scan_double_quote(word, i);
                highlight_double_quoted(shell, &word[i..end], out);
                i = end;
            }
            b'`' => {
                let end = scan_backtick(word, i);
                let closed = end > i + 1 && bytes.get(end - 1) == Some(&b'`');
                let color = if closed { COLOR_STRING } else { COLOR_ERROR };
                emit(out, color, &word[i..end]);
                i = end;
            }
            b'$' => {
                let end = scan_dollar(word, i);
                highlight_dollar(shell, &word[i..end], out);
                i = end;
            }
            _ => {
                let start = i;
                while i < bytes.len() && !matches!(bytes[i], b'\\' | b'\'' | b'"' | b'`' | b'$') {
                    i += 1;
                }
                out.push_str(&word[start..i]);
            }
        }
    }
}

fn highlight_double_quoted(shell: &Shell, span: &str, out: &mut String) {
    let bytes = span.as_bytes();
    let closed = span.len() >= 2 && bytes[span.len() - 1] == b'"';
    if !closed {
        emit(out, COLOR_ERROR, span);
        return;
    }

    let mut i = 0;
    let mut lit_start = 0;
    // Skip opening quote into the first literal chunk.
    i += 1;
    while i + 1 < bytes.len() {
        match bytes[i] {
            b'\\' => {
                i += 1;
                if i + 1 < bytes.len() {
                    let ch_len = span[i..].chars().next().map_or(1, char::len_utf8);
                    i += ch_len;
                }
            }
            b'$' => {
                let end = scan_dollar(span, i).min(span.len() - 1);
                if end > i + 1 {
                    emit(out, COLOR_STRING, &span[lit_start..i]);
                    highlight_dollar(shell, &span[i..end], out);
                    i = end;
                    lit_start = i;
                } else {
                    i += 1;
                }
            }
            _ => i += 1,
        }
    }
    emit(out, COLOR_STRING, &span[lit_start..]);
}

fn highlight_dollar(shell: &Shell, span: &str, out: &mut String) {
    let bytes = span.as_bytes();
    match bytes.get(1).copied() {
        Some(b'\'') => {
            let closed = span.len() >= 3 && bytes[span.len() - 1] == b'\'';
            let color = if closed { COLOR_STRING } else { COLOR_ERROR };
            emit(out, color, span);
        }
        Some(b'{') => {
            let closed = span.len() >= 3 && bytes[span.len() - 1] == b'}';
            let color = if closed { COLOR_VARIABLE } else { COLOR_ERROR };
            emit(out, color, span);
        }
        Some(b'(') => {
            let closed = span.len() >= 3 && bytes[span.len() - 1] == b')';
            if !closed {
                emit(out, COLOR_ERROR, span);
            } else if bytes.get(2) == Some(&b'(')
                && span.len() >= 5
                && bytes[span.len() - 2] == b')'
            {
                emit(out, COLOR_OPERATOR, "$((");
                emit(out, COLOR_VARIABLE, &span[3..span.len() - 2]);
                emit(out, COLOR_OPERATOR, "))");
            } else {
                emit(out, COLOR_OPERATOR, "$(");
                highlight_segment(shell, &span[2..span.len() - 1], out);
                emit(out, COLOR_OPERATOR, ")");
            }
        }
        Some(_) => emit(out, COLOR_VARIABLE, span),
        None => out.push_str(span),
    }
}

fn is_special_param(b: u8) -> bool {
    matches!(
        b,
        b'?' | b'$' | b'!' | b'#' | b'@' | b'*' | b'-' | b'0'..=b'9'
    )
}

fn is_plain_word(word: &str) -> bool {
    !word
        .bytes()
        .any(|b| matches!(b, b'\'' | b'"' | b'\\' | b'$' | b'`'))
}

fn is_keyword(word: &str) -> bool {
    parse::KEYWORDS.binary_search(&word).is_ok() || word == "]]"
}

fn keeps_command_position(keyword: &str) -> bool {
    matches!(
        keyword,
        "if" | "then" | "else" | "elif" | "do" | "while" | "until" | "time" | "!" | "{"
    )
}

fn find_assignment_eq(word: &str) -> Option<usize> {
    let eq = word.find('=')?;
    let lhs = &word[..eq];
    if lhs.is_empty() {
        return None;
    }
    let name = lhs.strip_suffix('+').unwrap_or(lhs);
    let name = match name.find('[') {
        Some(idx) if name.ends_with(']') => &name[..idx],
        Some(_) => return None,
        None => name,
    };
    parse::is_name(name).then_some(eq)
}

/// Check whether `word` names a valid command (function, alias, executable on
/// `PATH`, or executable path containing `/`).
pub fn command_exists(shell: &Shell, word: &str) -> bool {
    if word.is_empty() {
        return false;
    }
    if shell.functions.contains_key(word) || shell.aliases.contains_key(word) {
        return true;
    }
    if word.contains('/') {
        return is_executable_file(word);
    }
    if shell.find_in_path(word).is_some() {
        return true;
    }
    let path_var = shell.vars.value("PATH").unwrap_or("/bin");
    for dir in path_var.split(':') {
        let dir = if dir.is_empty() { "." } else { dir };
        let full = path::join(dir, word);
        if is_executable_file(&full) {
            return true;
        }
    }
    false
}

pub(crate) fn is_executable_file(file_path: &str) -> bool {
    fs::metadata(file_path).is_ok_and(|meta| meta.is_file() && meta.mode() & 0o111 != 0)
}
