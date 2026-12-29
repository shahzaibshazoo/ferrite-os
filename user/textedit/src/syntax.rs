//! Fast line-by-line syntax tokenizer with a small reusable interface.
//!
//! Designed to be copied into or shared with other editors without depending
//! on any terminal or UI types. Call [`tokenize_line`] for each line in order,
//! passing the [`LineState`] returned from the previous line.

use alloc::collections::BTreeMap;
use alloc::vec::Vec;

/// Supported syntax languages.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Language {
    /// Unhighlighted plain text.
    #[default]
    Plain,
    /// Rust source code.
    Rust,
    /// POSIX shell scripts.
    Shell,
    /// C source and header files.
    C,
    /// Python source code.
    Python,
    /// JSON data files.
    Json,
    /// TOML configuration files.
    Toml,
    /// INI and `key = value` configuration files.
    Config,
    /// Markdown documents.
    Markdown,
    /// HTML and XML markup.
    Html,
    /// CSS stylesheets.
    Css,
    /// JavaScript and TypeScript source.
    JavaScript,
    /// AArch64 and general assembly files.
    Assembly,
}

impl Language {
    /// Short display name for status bars.
    pub const fn name(self) -> &'static str {
        match self {
            Language::Plain => "Plain",
            Language::Rust => "Rust",
            Language::Shell => "Shell",
            Language::C => "C",
            Language::Python => "Python",
            Language::Json => "JSON",
            Language::Toml => "TOML",
            Language::Config => "Config",
            Language::Markdown => "Markdown",
            Language::Html => "HTML",
            Language::Css => "CSS",
            Language::JavaScript => "JS",
            Language::Assembly => "Asm",
        }
    }

    /// Prefix used when toggling single-line comments.
    pub const fn line_comment(self) -> Option<&'static str> {
        match self {
            Language::Rust | Language::C | Language::JavaScript | Language::Assembly => Some("//"),
            Language::Shell | Language::Python | Language::Toml | Language::Config => Some("#"),
            Language::Plain
            | Language::Json
            | Language::Markdown
            | Language::Html
            | Language::Css => None,
        }
    }

    /// Block comment delimiters for languages without line comments.
    pub const fn block_comment(self) -> Option<(&'static str, &'static str)> {
        match self {
            Language::Html => Some(("<!--", "-->")),
            Language::Css | Language::C | Language::Rust | Language::JavaScript => {
                Some(("/*", "*/"))
            }
            _ => None,
        }
    }

    /// Detect a language from a file path or name.
    pub fn from_path(path: &str) -> Language {
        let base = path.rsplit('/').next().unwrap_or(path);
        match base {
            "Cargo.lock" | "Cargo.toml" => return Language::Toml,
            ".bashrc" | ".profile" | ".shrc" | "bashrc" | "profile" => return Language::Shell,
            "fstab" | "hosts" | "passwd" | "group" | "resolv.conf" => return Language::Config,
            _ => {}
        }
        let ext = match base.rsplit_once('.') {
            Some((_, e)) if !e.is_empty() => e,
            _ => return Language::Plain,
        };
        if ext.eq_ignore_ascii_case("rs") {
            Language::Rust
        } else if ext.eq_ignore_ascii_case("sh")
            || ext.eq_ignore_ascii_case("bash")
            || ext.eq_ignore_ascii_case("zsh")
            || ext.eq_ignore_ascii_case("ash")
        {
            Language::Shell
        } else if ext.eq_ignore_ascii_case("c") || ext.eq_ignore_ascii_case("h") {
            Language::C
        } else if ext.eq_ignore_ascii_case("py") || ext.eq_ignore_ascii_case("pyi") {
            Language::Python
        } else if ext.eq_ignore_ascii_case("json") || ext.eq_ignore_ascii_case("jsonc") {
            Language::Json
        } else if ext.eq_ignore_ascii_case("toml") {
            Language::Toml
        } else if ext.eq_ignore_ascii_case("conf")
            || ext.eq_ignore_ascii_case("cfg")
            || ext.eq_ignore_ascii_case("ini")
            || ext.eq_ignore_ascii_case("service")
            || ext.eq_ignore_ascii_case("env")
        {
            Language::Config
        } else if ext.eq_ignore_ascii_case("md") || ext.eq_ignore_ascii_case("markdown") {
            Language::Markdown
        } else if ext.eq_ignore_ascii_case("html")
            || ext.eq_ignore_ascii_case("htm")
            || ext.eq_ignore_ascii_case("xml")
            || ext.eq_ignore_ascii_case("svg")
        {
            Language::Html
        } else if ext.eq_ignore_ascii_case("css") {
            Language::Css
        } else if ext.eq_ignore_ascii_case("js")
            || ext.eq_ignore_ascii_case("mjs")
            || ext.eq_ignore_ascii_case("cjs")
            || ext.eq_ignore_ascii_case("jsx")
            || ext.eq_ignore_ascii_case("ts")
        {
            Language::JavaScript
        } else if ext.eq_ignore_ascii_case("s") || ext.eq_ignore_ascii_case("asm") {
            Language::Assembly
        } else {
            Language::Plain
        }
    }

    /// Detect a language from the first line (shebang or document header).
    pub fn from_first_line(line: &str) -> Language {
        let trimmed = line.trim_start();
        if let Some(rest) = trimmed.strip_prefix("#!") {
            let lower_contains = |needle: &str| {
                rest.as_bytes()
                    .windows(needle.len())
                    .any(|w| w.eq_ignore_ascii_case(needle.as_bytes()))
            };
            if lower_contains("python") {
                return Language::Python;
            }
            if lower_contains("node") || lower_contains("deno") {
                return Language::JavaScript;
            }
            if lower_contains("sh") || lower_contains("bash") || lower_contains("zsh") {
                return Language::Shell;
            }
        }
        if trimmed
            .as_bytes()
            .get(..9)
            .is_some_and(|p| p.eq_ignore_ascii_case(b"<!doctype"))
        {
            return Language::Html;
        }
        Language::Plain
    }

    /// Detect a language from an optional path and optional first line.
    pub fn detect(path: Option<&str>, first_line: Option<&str>) -> Language {
        if let Some(p) = path {
            let by_path = Language::from_path(p);
            if by_path != Language::Plain {
                return by_path;
            }
        }
        first_line
            .map(Language::from_first_line)
            .unwrap_or(Language::Plain)
    }
}

/// Semantic highlight class of a token span.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TokenKind {
    /// Regular text or identifiers.
    Normal,
    /// Language keywords and control flow.
    Keyword,
    /// Built-in and user type names.
    Type,
    /// String and character literals.
    String,
    /// Numeric literals.
    Number,
    /// Line and block comments.
    Comment,
    /// Function or label names.
    Function,
    /// Operators such as `+`, `&&`, `->`.
    Operator,
    /// Brackets, delimiters and punctuation.
    Punctuation,
    /// Macros, preprocessor lines and assembly directives.
    Macro,
    /// Booleans, null values, registers and uppercase constants.
    Constant,
    /// Keys, properties and shell variables.
    Variable,
    /// Markup tags, CSS selectors and Markdown headings.
    Tag,
    /// Attributes and decorators.
    Attribute,
    /// Escape sequences and HTML entities.
    Escape,
}

/// A highlighted byte span within one line (`start..end`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Token {
    /// Start byte offset in the line.
    pub start: usize,
    /// Exclusive end byte offset in the line.
    pub end: usize,
    /// Semantic kind of this span.
    pub kind: TokenKind,
}

/// Small copyable state carried from the end of one line to the start of the next.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct LineState {
    mode: u8,
    /// Auxiliary depth or hash count (nested Rust comments or raw strings).
    aux: u8,
}

const MODE_NORMAL: u8 = 0;
const MODE_BLOCK_COMMENT: u8 = 1;
const MODE_RAW_STRING: u8 = 2;
const MODE_TRIPLE_DOUBLE: u8 = 3;
const MODE_TRIPLE_SINGLE: u8 = 4;
const MODE_TEMPLATE_STRING: u8 = 5;
const MODE_SINGLE_STRING: u8 = 6;
const MODE_DOUBLE_STRING: u8 = 7;
const MODE_HTML_COMMENT: u8 = 8;
const MODE_MD_FENCE: u8 = 9;
const MODE_HTML_TAG: u8 = 10;

impl LineState {
    /// Initial state at the start of a document.
    pub const fn initial() -> Self {
        Self {
            mode: MODE_NORMAL,
            aux: 0,
        }
    }
}

/// Push a token span, coalescing with the previous token when adjacent and of
/// identical [`TokenKind`].
fn push_tok(out: &mut Vec<Token>, start: usize, end: usize, kind: TokenKind) {
    if start >= end {
        return;
    }
    if let Some(last) = out.last_mut()
        && last.kind == kind
        && last.end == start
    {
        last.end = end;
        return;
    }
    out.push(Token { start, end, kind });
}

/// Tokenize a single line (without trailing `\n`) for `lang`, starting in
/// `state`. Clears `out`, writes contiguous non-overlapping spans covering
/// `0..line.len()`, and returns the [`LineState`] for the next line.
pub fn tokenize_line(
    lang: Language,
    line: &str,
    state: LineState,
    out: &mut Vec<Token>,
) -> LineState {
    out.clear();
    if line.is_empty() {
        return state;
    }
    match lang {
        Language::Plain => {
            push_tok(out, 0, line.len(), TokenKind::Normal);
            LineState::initial()
        }
        Language::Rust => lex_rust(line, state, out),
        Language::Shell => lex_shell(line, state, out),
        Language::C => lex_c(line, state, out),
        Language::Python => lex_python(line, state, out),
        Language::Json => lex_json(line, out),
        Language::Toml => lex_toml(line, state, out),
        Language::Config => lex_config(line, out),
        Language::Markdown => lex_markdown(line, state, out),
        Language::Html => lex_html(line, state, out),
        Language::Css => lex_css(line, state, out),
        Language::JavaScript => lex_js(line, state, out),
        Language::Assembly => lex_asm(line, state, out),
    }
}

#[inline]
fn is_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_'
}

#[inline]
fn is_ident_cont(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

#[inline]
fn next_char_len(s: &str, idx: usize) -> usize {
    s[idx..].chars().next().map_or(1, char::len_utf8)
}

fn scan_number(b: &[u8], start: usize) -> usize {
    let mut i = start;
    if i + 1 < b.len()
        && b[i] == b'0'
        && matches!(b[i + 1], b'x' | b'X' | b'b' | b'B' | b'o' | b'O')
    {
        i += 2;
        while i < b.len() && (b[i].is_ascii_hexdigit() || b[i] == b'_') {
            i += 1;
        }
    } else {
        while i < b.len() && (b[i].is_ascii_digit() || b[i] == b'_') {
            i += 1;
        }
        if i + 1 < b.len() && b[i] == b'.' && b[i + 1].is_ascii_digit() {
            i += 1;
            while i < b.len() && (b[i].is_ascii_digit() || b[i] == b'_') {
                i += 1;
            }
        }
        if i < b.len() && matches!(b[i], b'e' | b'E') {
            let mut j = i + 1;
            if j < b.len() && matches!(b[j], b'+' | b'-') {
                j += 1;
            }
            if j < b.len() && b[j].is_ascii_digit() {
                i = j;
                while i < b.len() && (b[i].is_ascii_digit() || b[i] == b'_') {
                    i += 1;
                }
            }
        }
    }
    // Optional numeric suffix such as u32, usize, f64, UL.
    while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
        i += 1;
    }
    i
}

fn scan_quoted_string(
    line: &str,
    start: usize,
    quote: u8,
    allow_escapes: bool,
    skip_opening: bool,
    out: &mut Vec<Token>,
) -> (usize, bool) {
    let b = line.as_bytes();
    let mut i = start;
    let mut seg = start;
    if skip_opening && i < b.len() && b[i] == quote {
        i += 1;
    }
    while i < b.len() {
        if allow_escapes && b[i] == b'\\' && i + 1 < b.len() {
            push_tok(out, seg, i, TokenKind::String);
            let esc_end = i + 1 + next_char_len(line, i + 1);
            push_tok(out, i, esc_end, TokenKind::Escape);
            i = esc_end;
            seg = i;
            continue;
        }
        if b[i] == quote {
            i += 1;
            push_tok(out, seg, i, TokenKind::String);
            return (i, true);
        }
        i += next_char_len(line, i);
    }
    push_tok(out, seg, i, TokenKind::String);
    (i, false)
}

fn scan_block_comment(line: &str, start: usize, nested: bool, mut depth: u8) -> (usize, u8) {
    let b = line.as_bytes();
    let mut i = start;
    while i < b.len() {
        if nested && i + 1 < b.len() && b[i] == b'/' && b[i + 1] == b'*' {
            depth = depth.saturating_add(1);
            i += 2;
        } else if i + 1 < b.len() && b[i] == b'*' && b[i + 1] == b'/' {
            i += 2;
            depth = depth.saturating_sub(1);
            if depth == 0 {
                return (i, 0);
            }
        } else {
            i += next_char_len(line, i);
        }
    }
    (i, depth)
}

fn scan_raw_rust_string(line: &str, start: usize, hashes: u8) -> (usize, bool) {
    let b = line.as_bytes();
    let mut i = start;
    while i < b.len() {
        if b[i] == b'"' {
            let mut h = 0u8;
            let mut j = i + 1;
            while j < b.len() && b[j] == b'#' && h < hashes {
                h += 1;
                j += 1;
            }
            if h == hashes {
                return (j, true);
            }
        }
        i += next_char_len(line, i);
    }
    (i, false)
}

fn is_upper_constant(word: &str) -> bool {
    word.len() >= 2
        && word.bytes().any(|b| b.is_ascii_uppercase())
        && word
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
}

fn lex_rust(line: &str, mut state: LineState, out: &mut Vec<Token>) -> LineState {
    const KEYWORDS: &[&str] = &[
        "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum",
        "extern", "fn", "for", "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut",
        "pub", "ref", "return", "self", "Self", "static", "struct", "super", "trait", "type",
        "unsafe", "use", "where", "while",
    ];
    const TYPES: &[&str] = &[
        "bool", "char", "f32", "f64", "i8", "i16", "i32", "i64", "i128", "isize", "str", "u8",
        "u16", "u32", "u64", "u128", "usize", "String", "Vec", "Option", "Result", "Box", "Arc",
        "Rc",
    ];
    const CONSTS: &[&str] = &["true", "false", "None", "Some", "Ok", "Err"];

    let b = line.as_bytes();
    let mut i = 0;

    if state.mode == MODE_BLOCK_COMMENT {
        let (end, depth) = scan_block_comment(line, 0, true, state.aux.max(1));
        push_tok(out, 0, end, TokenKind::Comment);
        i = end;
        state = if depth > 0 {
            LineState {
                mode: MODE_BLOCK_COMMENT,
                aux: depth,
            }
        } else {
            LineState::initial()
        };
    } else if state.mode == MODE_RAW_STRING {
        let (end, closed) = scan_raw_rust_string(line, 0, state.aux);
        push_tok(out, 0, end, TokenKind::String);
        i = end;
        if closed {
            state = LineState::initial();
        }
    }

    while i < b.len() {
        if b[i] == b'/' && b.get(i + 1) == Some(&b'/') {
            push_tok(out, i, b.len(), TokenKind::Comment);
            return state;
        }
        if b[i] == b'/' && b.get(i + 1) == Some(&b'*') {
            let (end, depth) = scan_block_comment(line, i + 2, true, 1);
            push_tok(out, i, end, TokenKind::Comment);
            i = end;
            if depth > 0 {
                return LineState {
                    mode: MODE_BLOCK_COMMENT,
                    aux: depth,
                };
            }
            continue;
        }
        // Attributes #[...] or #![...]
        if b[i] == b'#'
            && (b.get(i + 1) == Some(&b'[')
                || (b.get(i + 1) == Some(&b'!') && b.get(i + 2) == Some(&b'[')))
        {
            let start = i;
            let mut depth = 0usize;
            while i < b.len() {
                if b[i] == b'[' {
                    depth += 1;
                } else if b[i] == b']' {
                    depth = depth.saturating_sub(1);
                    i += 1;
                    if depth == 0 {
                        break;
                    }
                    continue;
                }
                i += next_char_len(line, i);
            }
            push_tok(out, start, i, TokenKind::Attribute);
            continue;
        }
        // Raw string r#"..."# or br#"..."#
        if (b[i] == b'r' || (b[i] == b'b' && b.get(i + 1) == Some(&b'r')))
            && (i == 0 || !is_ident_cont(b[i - 1]))
        {
            let mut j = i + if b[i] == b'b' { 2 } else { 1 };
            let mut hashes = 0u8;
            while j < b.len() && b[j] == b'#' && hashes < 250 {
                hashes += 1;
                j += 1;
            }
            if j < b.len() && b[j] == b'"' {
                let (end, closed) = scan_raw_rust_string(line, j + 1, hashes);
                push_tok(out, i, end, TokenKind::String);
                i = end;
                if !closed {
                    return LineState {
                        mode: MODE_RAW_STRING,
                        aux: hashes,
                    };
                }
                continue;
            }
        }
        if b[i] == b'"' || (b[i] == b'b' && b.get(i + 1) == Some(&b'"')) {
            let start = i;
            let q = if b[i] == b'b' { i + 1 } else { i };
            if q > start {
                push_tok(out, start, q, TokenKind::String);
            }
            let (end, _) = scan_quoted_string(line, q, b'"', true, true, out);
            i = end;
            continue;
        }
        if b[i] == b'\'' {
            // Character literal vs lifetime.
            if i + 2 < b.len() && b[i + 1] == b'\\' {
                let (end, _) = scan_quoted_string(line, i, b'\'', true, true, out);
                i = end;
                continue;
            }
            let char_end = if i + 1 < b.len() {
                i + 1 + next_char_len(line, i + 1)
            } else {
                b.len()
            };
            if char_end < b.len() && b[char_end] == b'\'' {
                push_tok(out, i, char_end + 1, TokenKind::String);
                i = char_end + 1;
                continue;
            }
            if i + 1 < b.len() && is_ident_start(b[i + 1]) {
                let mut j = i + 2;
                while j < b.len() && is_ident_cont(b[j]) {
                    j += 1;
                }
                push_tok(out, i, j, TokenKind::Attribute);
                i = j;
                continue;
            }
        }
        if b[i].is_ascii_digit() {
            let end = scan_number(b, i);
            push_tok(out, i, end, TokenKind::Number);
            i = end;
            continue;
        }
        if is_ident_start(b[i]) {
            let start = i;
            i += 1;
            while i < b.len() && is_ident_cont(b[i]) {
                i += 1;
            }
            let word = &line[start..i];
            if b.get(i) == Some(&b'!') {
                i += 1;
                push_tok(out, start, i, TokenKind::Macro);
            } else if KEYWORDS.contains(&word) {
                push_tok(out, start, i, TokenKind::Keyword);
            } else if TYPES.contains(&word) {
                push_tok(out, start, i, TokenKind::Type);
            } else if CONSTS.contains(&word) || is_upper_constant(word) {
                push_tok(out, start, i, TokenKind::Constant);
            } else if b.get(i) == Some(&b'(') {
                push_tok(out, start, i, TokenKind::Function);
            } else if word.as_bytes()[0].is_ascii_uppercase() {
                push_tok(out, start, i, TokenKind::Type);
            } else {
                push_tok(out, start, i, TokenKind::Normal);
            }
            continue;
        }
        let step = next_char_len(line, i);
        let kind = classify_punct_or_op(b[i]);
        push_tok(out, i, i + step, kind);
        i += step;
    }
    state
}

fn lex_shell(line: &str, mut state: LineState, out: &mut Vec<Token>) -> LineState {
    const KEYWORDS: &[&str] = &[
        "if", "then", "else", "elif", "fi", "for", "in", "do", "done", "while", "until", "case",
        "esac", "function", "return", "exit", "local", "export", "unset", "readonly", "shift",
        "break", "continue", "trap", "set", "source", "eval", "exec", "true", "false",
    ];
    let b = line.as_bytes();
    let mut i = 0;

    if state.mode == MODE_SINGLE_STRING {
        let mut j = 0;
        while j < b.len() {
            if b[j] == b'\'' {
                j += 1;
                push_tok(out, 0, j, TokenKind::String);
                state = LineState::initial();
                i = j;
                break;
            }
            j += next_char_len(line, j);
        }
        if state.mode == MODE_SINGLE_STRING {
            push_tok(out, 0, b.len(), TokenKind::String);
            return state;
        }
    } else if state.mode == MODE_DOUBLE_STRING {
        let (end, closed) = scan_quoted_string(line, 0, b'"', true, false, out);
        i = end;
        if !closed {
            return state;
        }
        state = LineState::initial();
    }

    while i < b.len() {
        if b[i] == b'#' && (i == 0 || b[i - 1].is_ascii_whitespace() || b[i - 1] == b';') {
            push_tok(out, i, b.len(), TokenKind::Comment);
            return state;
        }
        if b[i] == b'\'' {
            let start = i;
            i += 1;
            let mut closed = false;
            while i < b.len() {
                if b[i] == b'\'' {
                    i += 1;
                    closed = true;
                    break;
                }
                i += next_char_len(line, i);
            }
            push_tok(out, start, i, TokenKind::String);
            if !closed {
                return LineState {
                    mode: MODE_SINGLE_STRING,
                    aux: 0,
                };
            }
            continue;
        }
        if b[i] == b'"' {
            let (end, closed) = scan_quoted_string(line, i, b'"', true, true, out);
            i = end;
            if !closed {
                return LineState {
                    mode: MODE_DOUBLE_STRING,
                    aux: 0,
                };
            }
            continue;
        }
        if b[i] == b'$' {
            let start = i;
            i += 1;
            if i < b.len() && b[i] == b'{' {
                while i < b.len() && b[i] != b'}' {
                    i += next_char_len(line, i);
                }
                if i < b.len() {
                    i += 1;
                }
            } else if i < b.len() && matches!(b[i], b'?' | b'!' | b'$' | b'#' | b'*' | b'@' | b'-')
            {
                i += 1;
            } else {
                while i < b.len() && is_ident_cont(b[i]) {
                    i += 1;
                }
            }
            push_tok(out, start, i, TokenKind::Variable);
            continue;
        }
        if b[i].is_ascii_digit() && (i == 0 || !is_ident_cont(b[i - 1])) {
            let end = scan_number(b, i);
            push_tok(out, i, end, TokenKind::Number);
            i = end;
            continue;
        }
        if is_ident_start(b[i]) {
            let start = i;
            i += 1;
            while i < b.len() && is_ident_cont(b[i]) {
                i += 1;
            }
            let word = &line[start..i];
            if b.get(i) == Some(&b'=') {
                push_tok(out, start, i, TokenKind::Variable);
            } else if KEYWORDS.contains(&word) {
                push_tok(out, start, i, TokenKind::Keyword);
            } else {
                push_tok(out, start, i, TokenKind::Normal);
            }
            continue;
        }
        let step = next_char_len(line, i);
        push_tok(out, i, i + step, classify_punct_or_op(b[i]));
        i += step;
    }
    state
}

fn lex_c(line: &str, mut state: LineState, out: &mut Vec<Token>) -> LineState {
    const KEYWORDS: &[&str] = &[
        "auto", "break", "case", "const", "continue", "default", "do", "else", "enum", "extern",
        "for", "goto", "if", "inline", "register", "restrict", "return", "sizeof", "static",
        "struct", "switch", "typedef", "union", "volatile", "while",
    ];
    const TYPES: &[&str] = &[
        "void",
        "char",
        "short",
        "int",
        "long",
        "float",
        "double",
        "signed",
        "unsigned",
        "bool",
        "size_t",
        "ssize_t",
        "uint8_t",
        "uint16_t",
        "uint32_t",
        "uint64_t",
        "int8_t",
        "int16_t",
        "int32_t",
        "int64_t",
        "uintptr_t",
        "FILE",
    ];
    const CONSTS: &[&str] = &["NULL", "true", "false"];

    let b = line.as_bytes();
    let mut i = 0;

    if state.mode == MODE_BLOCK_COMMENT {
        let (end, depth) = scan_block_comment(line, 0, false, 1);
        push_tok(out, 0, end, TokenKind::Comment);
        i = end;
        state = if depth > 0 {
            state
        } else {
            LineState::initial()
        };
    }

    // Preprocessor directive at start of line.
    if state.mode == MODE_NORMAL && i == 0 {
        let ws = b.iter().take_while(|c| c.is_ascii_whitespace()).count();
        if b.get(ws) == Some(&b'#') {
            push_tok(out, 0, ws, TokenKind::Normal);
            let mut j = ws + 1;
            while j < b.len() && b[j].is_ascii_whitespace() {
                j += 1;
            }
            while j < b.len() && is_ident_cont(b[j]) {
                j += 1;
            }
            push_tok(out, ws, j, TokenKind::Macro);
            i = j;
        }
    }

    while i < b.len() {
        if b[i] == b'/' && b.get(i + 1) == Some(&b'/') {
            push_tok(out, i, b.len(), TokenKind::Comment);
            return state;
        }
        if b[i] == b'/' && b.get(i + 1) == Some(&b'*') {
            let (end, depth) = scan_block_comment(line, i + 2, false, 1);
            push_tok(out, i, end, TokenKind::Comment);
            i = end;
            if depth > 0 {
                return LineState {
                    mode: MODE_BLOCK_COMMENT,
                    aux: 1,
                };
            }
            continue;
        }
        if b[i] == b'"' || b[i] == b'\'' {
            let (end, _) = scan_quoted_string(line, i, b[i], true, true, out);
            i = end;
            continue;
        }
        if b[i].is_ascii_digit() {
            let end = scan_number(b, i);
            push_tok(out, i, end, TokenKind::Number);
            i = end;
            continue;
        }
        if is_ident_start(b[i]) {
            let start = i;
            i += 1;
            while i < b.len() && is_ident_cont(b[i]) {
                i += 1;
            }
            let word = &line[start..i];
            if KEYWORDS.contains(&word) {
                push_tok(out, start, i, TokenKind::Keyword);
            } else if TYPES.contains(&word) {
                push_tok(out, start, i, TokenKind::Type);
            } else if CONSTS.contains(&word) || is_upper_constant(word) {
                push_tok(out, start, i, TokenKind::Constant);
            } else if b.get(i) == Some(&b'(') {
                push_tok(out, start, i, TokenKind::Function);
            } else {
                push_tok(out, start, i, TokenKind::Normal);
            }
            continue;
        }
        let step = next_char_len(line, i);
        push_tok(out, i, i + step, classify_punct_or_op(b[i]));
        i += step;
    }
    state
}

fn scan_triple_string(line: &str, start: usize, quote: u8) -> (usize, bool) {
    let b = line.as_bytes();
    let mut i = start;
    while i < b.len() {
        if b[i] == b'\\' && i + 1 < b.len() {
            i += 1 + next_char_len(line, i + 1);
            continue;
        }
        if i + 2 < b.len() && b[i] == quote && b[i + 1] == quote && b[i + 2] == quote {
            return (i + 3, true);
        }
        i += next_char_len(line, i);
    }
    (i, false)
}

fn lex_python(line: &str, mut state: LineState, out: &mut Vec<Token>) -> LineState {
    const KEYWORDS: &[&str] = &[
        "and", "as", "assert", "async", "await", "break", "case", "class", "continue", "def",
        "del", "elif", "else", "except", "finally", "for", "from", "global", "if", "import", "in",
        "is", "lambda", "match", "nonlocal", "not", "or", "pass", "raise", "return", "try",
        "while", "with", "yield",
    ];
    const TYPES: &[&str] = &[
        "int", "str", "float", "bool", "list", "dict", "set", "tuple", "bytes", "object",
    ];
    const CONSTS: &[&str] = &["True", "False", "None", "self"];

    let b = line.as_bytes();
    let mut i = 0;

    if state.mode == MODE_TRIPLE_DOUBLE || state.mode == MODE_TRIPLE_SINGLE {
        let q = if state.mode == MODE_TRIPLE_DOUBLE {
            b'"'
        } else {
            b'\''
        };
        let (end, closed) = scan_triple_string(line, 0, q);
        push_tok(out, 0, end, TokenKind::String);
        i = end;
        if !closed {
            return state;
        }
        state = LineState::initial();
    }

    while i < b.len() {
        if b[i] == b'#' {
            push_tok(out, i, b.len(), TokenKind::Comment);
            return state;
        }
        if b[i] == b'@' && (i == 0 || b[..i].iter().all(u8::is_ascii_whitespace)) {
            let start = i;
            i += 1;
            while i < b.len() && (is_ident_cont(b[i]) || b[i] == b'.') {
                i += 1;
            }
            push_tok(out, start, i, TokenKind::Attribute);
            continue;
        }
        if b[i] == b'"' || b[i] == b'\'' {
            let q = b[i];
            if i + 2 < b.len() && b[i + 1] == q && b[i + 2] == q {
                let (end, closed) = scan_triple_string(line, i + 3, q);
                push_tok(out, i, end, TokenKind::String);
                i = end;
                if !closed {
                    return LineState {
                        mode: if q == b'"' {
                            MODE_TRIPLE_DOUBLE
                        } else {
                            MODE_TRIPLE_SINGLE
                        },
                        aux: 0,
                    };
                }
                continue;
            }
            let (end, _) = scan_quoted_string(line, i, q, true, true, out);
            i = end;
            continue;
        }
        if b[i].is_ascii_digit() {
            let end = scan_number(b, i);
            push_tok(out, i, end, TokenKind::Number);
            i = end;
            continue;
        }
        if is_ident_start(b[i]) {
            let start = i;
            i += 1;
            while i < b.len() && is_ident_cont(b[i]) {
                i += 1;
            }
            // String prefixes like f"...", r"...", b"...".
            let word = &line[start..i];
            if i < b.len()
                && matches!(b[i], b'"' | b'\'')
                && word.len() <= 2
                && word
                    .bytes()
                    .all(|c| matches!(c.to_ascii_lowercase(), b'r' | b'f' | b'b' | b'u'))
            {
                push_tok(out, start, i, TokenKind::String);
                continue;
            }
            if KEYWORDS.contains(&word) {
                push_tok(out, start, i, TokenKind::Keyword);
            } else if TYPES.contains(&word) {
                push_tok(out, start, i, TokenKind::Type);
            } else if CONSTS.contains(&word) || is_upper_constant(word) {
                push_tok(out, start, i, TokenKind::Constant);
            } else if b.get(i) == Some(&b'(') {
                push_tok(out, start, i, TokenKind::Function);
            } else {
                push_tok(out, start, i, TokenKind::Normal);
            }
            continue;
        }
        let step = next_char_len(line, i);
        push_tok(out, i, i + step, classify_punct_or_op(b[i]));
        i += step;
    }
    state
}

fn lex_json(line: &str, out: &mut Vec<Token>) -> LineState {
    let b = line.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'/' && b.get(i + 1) == Some(&b'/') {
            push_tok(out, i, b.len(), TokenKind::Comment);
            return LineState::initial();
        }
        if b[i] == b'"' {
            let before = out.len();
            let (end, _) = scan_quoted_string(line, i, b'"', true, true, out);
            // If followed by ':', reclassify string tokens as Variable (key).
            let mut k = end;
            while k < b.len() && b[k].is_ascii_whitespace() {
                k += 1;
            }
            if b.get(k) == Some(&b':') {
                for tok in &mut out[before..] {
                    if tok.kind == TokenKind::String {
                        tok.kind = TokenKind::Variable;
                    }
                }
            }
            i = end;
            continue;
        }
        if b[i].is_ascii_digit() || (b[i] == b'-' && b.get(i + 1).is_some_and(u8::is_ascii_digit)) {
            let start = i;
            let end = scan_number(b, if b[i] == b'-' { i + 1 } else { i });
            push_tok(out, start, end, TokenKind::Number);
            i = end;
            continue;
        }
        if is_ident_start(b[i]) {
            let start = i;
            while i < b.len() && is_ident_cont(b[i]) {
                i += 1;
            }
            let word = &line[start..i];
            let kind = if matches!(word, "true" | "false" | "null") {
                TokenKind::Constant
            } else {
                TokenKind::Normal
            };
            push_tok(out, start, i, kind);
            continue;
        }
        let step = next_char_len(line, i);
        push_tok(out, i, i + step, classify_punct_or_op(b[i]));
        i += step;
    }
    LineState::initial()
}

fn lex_toml(line: &str, mut state: LineState, out: &mut Vec<Token>) -> LineState {
    let b = line.as_bytes();
    let mut i = 0;

    if state.mode == MODE_TRIPLE_DOUBLE || state.mode == MODE_TRIPLE_SINGLE {
        let q = if state.mode == MODE_TRIPLE_DOUBLE {
            b'"'
        } else {
            b'\''
        };
        let (end, closed) = scan_triple_string(line, 0, q);
        push_tok(out, 0, end, TokenKind::String);
        i = end;
        if !closed {
            return state;
        }
        state = LineState::initial();
    }

    if state.mode == MODE_NORMAL {
        let ws = b.iter().take_while(|c| c.is_ascii_whitespace()).count();
        if ws > 0 {
            push_tok(out, 0, ws, TokenKind::Normal);
            i = ws;
        }
        if b.get(i) == Some(&b'[') {
            let start = i;
            while i < b.len() && b[i] != b'#' {
                i += next_char_len(line, i);
            }
            push_tok(out, start, i, TokenKind::Tag);
        } else if i < b.len()
            && b[i] != b'#'
            && let Some(eq) = b[i..].iter().position(|&c| c == b'=')
        {
            let eq_pos = i + eq;
            // Ensure no '#' precedes '=' outside quotes.
            if !b[i..eq_pos].contains(&b'#') {
                push_tok(out, i, eq_pos, TokenKind::Variable);
                push_tok(out, eq_pos, eq_pos + 1, TokenKind::Operator);
                i = eq_pos + 1;
            }
        }
    }

    while i < b.len() {
        if b[i] == b'#' {
            push_tok(out, i, b.len(), TokenKind::Comment);
            return state;
        }
        if b[i] == b'"' || b[i] == b'\'' {
            let q = b[i];
            if i + 2 < b.len() && b[i + 1] == q && b[i + 2] == q {
                let (end, closed) = scan_triple_string(line, i + 3, q);
                push_tok(out, i, end, TokenKind::String);
                i = end;
                if !closed {
                    return LineState {
                        mode: if q == b'"' {
                            MODE_TRIPLE_DOUBLE
                        } else {
                            MODE_TRIPLE_SINGLE
                        },
                        aux: 0,
                    };
                }
                continue;
            }
            let (end, _) = scan_quoted_string(line, i, q, q == b'"', true, out);
            i = end;
            continue;
        }
        if b[i].is_ascii_digit()
            || (matches!(b[i], b'+' | b'-') && b.get(i + 1).is_some_and(u8::is_ascii_digit))
        {
            let start = i;
            let mut end = scan_number(
                b,
                if matches!(b[i], b'+' | b'-') {
                    i + 1
                } else {
                    i
                },
            );
            // Dates such as 2026-12-28.
            while end < b.len()
                && (b[end].is_ascii_digit() || matches!(b[end], b'-' | b':' | b'T' | b'Z'))
            {
                end += 1;
            }
            push_tok(out, start, end, TokenKind::Number);
            i = end;
            continue;
        }
        if is_ident_start(b[i]) {
            let start = i;
            while i < b.len() && (is_ident_cont(b[i]) || b[i] == b'-') {
                i += 1;
            }
            let word = &line[start..i];
            let kind = if matches!(word, "true" | "false") {
                TokenKind::Constant
            } else {
                TokenKind::Normal
            };
            push_tok(out, start, i, kind);
            continue;
        }
        let step = next_char_len(line, i);
        push_tok(out, i, i + step, classify_punct_or_op(b[i]));
        i += step;
    }
    state
}

fn lex_config(line: &str, out: &mut Vec<Token>) -> LineState {
    let b = line.as_bytes();
    let ws = b.iter().take_while(|c| c.is_ascii_whitespace()).count();
    if ws > 0 {
        push_tok(out, 0, ws, TokenKind::Normal);
    }
    let mut i = ws;
    if i >= b.len() {
        return LineState::initial();
    }
    if matches!(b[i], b'#' | b';') {
        push_tok(out, i, b.len(), TokenKind::Comment);
        return LineState::initial();
    }
    if b[i] == b'[' {
        let start = i;
        while i < b.len() && b[i] != b']' {
            i += next_char_len(line, i);
        }
        if i < b.len() {
            i += 1;
        }
        push_tok(out, start, i, TokenKind::Tag);
        if i < b.len() {
            push_tok(out, i, b.len(), TokenKind::Comment);
        }
        return LineState::initial();
    }
    if let Some(eq) = b[i..].iter().position(|&c| c == b'=') {
        let eq_pos = i + eq;
        push_tok(out, i, eq_pos, TokenKind::Variable);
        push_tok(out, eq_pos, eq_pos + 1, TokenKind::Operator);
        i = eq_pos + 1;
    }
    while i < b.len() {
        if matches!(b[i], b'#' | b';') && (i == 0 || b[i - 1].is_ascii_whitespace()) {
            push_tok(out, i, b.len(), TokenKind::Comment);
            return LineState::initial();
        }
        if b[i] == b'"' || b[i] == b'\'' {
            let (end, _) = scan_quoted_string(line, i, b[i], true, true, out);
            i = end;
            continue;
        }
        if b[i].is_ascii_digit() {
            let end = scan_number(b, i);
            push_tok(out, i, end, TokenKind::Number);
            i = end;
            continue;
        }
        if is_ident_start(b[i]) {
            let start = i;
            while i < b.len() && (is_ident_cont(b[i]) || b[i] == b'-') {
                i += 1;
            }
            let word = &line[start..i];
            let kind = if word.eq_ignore_ascii_case("true")
                || word.eq_ignore_ascii_case("false")
                || word.eq_ignore_ascii_case("yes")
                || word.eq_ignore_ascii_case("no")
                || word.eq_ignore_ascii_case("on")
                || word.eq_ignore_ascii_case("off")
            {
                TokenKind::Constant
            } else {
                TokenKind::Normal
            };
            push_tok(out, start, i, kind);
            continue;
        }
        let step = next_char_len(line, i);
        push_tok(out, i, i + step, TokenKind::Normal);
        i += step;
    }
    LineState::initial()
}

fn lex_markdown(line: &str, state: LineState, out: &mut Vec<Token>) -> LineState {
    let trimmed = line.trim_start();
    if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
        push_tok(out, 0, line.len(), TokenKind::Macro);
        return if state.mode == MODE_MD_FENCE {
            LineState::initial()
        } else {
            LineState {
                mode: MODE_MD_FENCE,
                aux: 0,
            }
        };
    }
    if state.mode == MODE_MD_FENCE {
        push_tok(out, 0, line.len(), TokenKind::String);
        return state;
    }
    if trimmed.starts_with('#') {
        push_tok(out, 0, line.len(), TokenKind::Tag);
        return state;
    }
    if trimmed.starts_with('>') {
        push_tok(out, 0, line.len(), TokenKind::Comment);
        return state;
    }
    let b = line.as_bytes();
    let mut i = 0;
    let ws = b.iter().take_while(|c| c.is_ascii_whitespace()).count();
    if ws < b.len() && matches!(b[ws], b'-' | b'*' | b'+') && b.get(ws + 1) == Some(&b' ') {
        push_tok(out, 0, ws, TokenKind::Normal);
        push_tok(out, ws, ws + 2, TokenKind::Operator);
        i = ws + 2;
    }
    while i < b.len() {
        if b[i] == b'`' {
            let start = i;
            i += 1;
            while i < b.len() && b[i] != b'`' {
                i += next_char_len(line, i);
            }
            if i < b.len() {
                i += 1;
            }
            push_tok(out, start, i, TokenKind::String);
            continue;
        }
        if b[i] == b'*' && b.get(i + 1) == Some(&b'*') {
            let start = i;
            i += 2;
            while i + 1 < b.len() && !(b[i] == b'*' && b[i + 1] == b'*') {
                i += next_char_len(line, i);
            }
            if i + 1 < b.len() {
                i += 2;
            } else {
                i = b.len();
            }
            push_tok(out, start, i, TokenKind::Keyword);
            continue;
        }
        if b[i] == b'[' {
            let start = i;
            let mut j = i + 1;
            while j < b.len() && b[j] != b']' {
                j += next_char_len(line, j);
            }
            if j < b.len() && b.get(j + 1) == Some(&b'(') {
                push_tok(out, start, j + 1, TokenKind::Function);
                let url_start = j + 1;
                let mut k = url_start + 1;
                while k < b.len() && b[k] != b')' {
                    k += next_char_len(line, k);
                }
                if k < b.len() {
                    k += 1;
                }
                push_tok(out, url_start, k, TokenKind::Attribute);
                i = k;
                continue;
            }
        }
        let step = next_char_len(line, i);
        push_tok(out, i, i + step, TokenKind::Normal);
        i += step;
    }
    state
}

fn lex_html(line: &str, mut state: LineState, out: &mut Vec<Token>) -> LineState {
    let b = line.as_bytes();
    let mut i = 0;

    if state.mode == MODE_HTML_COMMENT {
        if let Some(pos) = line.find("-->") {
            let end = pos + 3;
            push_tok(out, 0, end, TokenKind::Comment);
            i = end;
            state = LineState::initial();
        } else {
            push_tok(out, 0, b.len(), TokenKind::Comment);
            return state;
        }
    }

    while i < b.len() {
        if state.mode == MODE_HTML_TAG {
            if b[i] == b'>' {
                push_tok(out, i, i + 1, TokenKind::Punctuation);
                i += 1;
                state = LineState::initial();
                continue;
            }
            if b[i] == b'/' && b.get(i + 1) == Some(&b'>') {
                push_tok(out, i, i + 2, TokenKind::Punctuation);
                i += 2;
                state = LineState::initial();
                continue;
            }
            if b[i] == b'"' || b[i] == b'\'' {
                let (end, _) = scan_quoted_string(line, i, b[i], false, true, out);
                i = end;
                continue;
            }
            if is_ident_start(b[i]) {
                let start = i;
                while i < b.len() && (is_ident_cont(b[i]) || matches!(b[i], b'-' | b':')) {
                    i += 1;
                }
                push_tok(out, start, i, TokenKind::Attribute);
                continue;
            }
            let step = next_char_len(line, i);
            push_tok(out, i, i + step, classify_punct_or_op(b[i]));
            i += step;
            continue;
        }

        if line[i..].starts_with("<!--") {
            if let Some(rel) = line[i + 4..].find("-->") {
                let end = i + 4 + rel + 3;
                push_tok(out, i, end, TokenKind::Comment);
                i = end;
            } else {
                push_tok(out, i, b.len(), TokenKind::Comment);
                return LineState {
                    mode: MODE_HTML_COMMENT,
                    aux: 0,
                };
            }
            continue;
        }
        if b[i] == b'<' {
            if b.get(i + 1) == Some(&b'!') {
                let start = i;
                while i < b.len() && b[i] != b'>' {
                    i += next_char_len(line, i);
                }
                if i < b.len() {
                    i += 1;
                }
                push_tok(out, start, i, TokenKind::Macro);
                continue;
            }
            let open_end = if b.get(i + 1) == Some(&b'/') {
                i + 2
            } else {
                i + 1
            };
            push_tok(out, i, open_end, TokenKind::Punctuation);
            i = open_end;
            let name_start = i;
            while i < b.len() && (is_ident_cont(b[i]) || matches!(b[i], b'-' | b':')) {
                i += 1;
            }
            push_tok(out, name_start, i, TokenKind::Tag);
            state = LineState {
                mode: MODE_HTML_TAG,
                aux: 0,
            };
            continue;
        }
        if b[i] == b'&' {
            let start = i;
            let mut j = i + 1;
            while j < b.len() && j - start < 12 && b[j] != b';' && !b[j].is_ascii_whitespace() {
                j += 1;
            }
            if j < b.len() && b[j] == b';' {
                push_tok(out, start, j + 1, TokenKind::Escape);
                i = j + 1;
                continue;
            }
        }
        let step = next_char_len(line, i);
        push_tok(out, i, i + step, TokenKind::Normal);
        i += step;
    }
    state
}

fn lex_css(line: &str, mut state: LineState, out: &mut Vec<Token>) -> LineState {
    let b = line.as_bytes();
    let mut i = 0;

    if state.mode == MODE_BLOCK_COMMENT {
        let (end, depth) = scan_block_comment(line, 0, false, 1);
        push_tok(out, 0, end, TokenKind::Comment);
        i = end;
        if depth > 0 {
            return state;
        }
        state = LineState::initial();
    }

    // Track whether this line looks like a property declaration (`prop: value`).
    let colon_pos = b[i..].iter().position(|&c| c == b':').map(|p| i + p);
    let brace_pos = b[i..].iter().position(|&c| c == b'{').map(|p| i + p);
    let is_decl = colon_pos.is_some_and(|c| brace_pos.is_none_or(|br| c < br));

    while i < b.len() {
        if b[i] == b'/' && b.get(i + 1) == Some(&b'*') {
            let (end, depth) = scan_block_comment(line, i + 2, false, 1);
            push_tok(out, i, end, TokenKind::Comment);
            i = end;
            if depth > 0 {
                return LineState {
                    mode: MODE_BLOCK_COMMENT,
                    aux: 1,
                };
            }
            continue;
        }
        if b[i] == b'"' || b[i] == b'\'' {
            let (end, _) = scan_quoted_string(line, i, b[i], true, true, out);
            i = end;
            continue;
        }
        if b[i] == b'@' {
            let start = i;
            i += 1;
            while i < b.len() && (is_ident_cont(b[i]) || b[i] == b'-') {
                i += 1;
            }
            push_tok(out, start, i, TokenKind::Macro);
            continue;
        }
        if b[i] == b'!' && line[i..].starts_with("!important") {
            push_tok(out, i, i + 10, TokenKind::Keyword);
            i += 10;
            continue;
        }
        if b[i] == b'#' {
            let start = i;
            i += 1;
            while i < b.len() && (b[i].is_ascii_hexdigit() || is_ident_cont(b[i]) || b[i] == b'-') {
                i += 1;
            }
            let kind = if is_decl && colon_pos.is_some_and(|c| start > c) {
                TokenKind::Number
            } else {
                TokenKind::Tag
            };
            push_tok(out, start, i, kind);
            continue;
        }
        if b[i] == b'.'
            && b.get(i + 1)
                .is_some_and(|&c| is_ident_start(c) || c == b'-')
        {
            let start = i;
            i += 1;
            while i < b.len() && (is_ident_cont(b[i]) || b[i] == b'-') {
                i += 1;
            }
            push_tok(out, start, i, TokenKind::Tag);
            continue;
        }
        if b[i].is_ascii_digit() {
            let start = i;
            let mut end = scan_number(b, i);
            if b.get(end) == Some(&b'%') {
                end += 1;
            }
            push_tok(out, start, end, TokenKind::Number);
            i = end;
            continue;
        }
        if is_ident_start(b[i]) || (b[i] == b'-' && b.get(i + 1) == Some(&b'-')) {
            let start = i;
            i += 1;
            while i < b.len() && (is_ident_cont(b[i]) || b[i] == b'-') {
                i += 1;
            }
            let kind = if is_decl && colon_pos.is_some_and(|c| start < c) {
                TokenKind::Variable
            } else if !is_decl && brace_pos.is_some() {
                TokenKind::Tag
            } else if b.get(i) == Some(&b'(') {
                TokenKind::Function
            } else {
                TokenKind::Normal
            };
            push_tok(out, start, i, kind);
            continue;
        }
        let step = next_char_len(line, i);
        push_tok(out, i, i + step, classify_punct_or_op(b[i]));
        i += step;
    }
    state
}

fn lex_js(line: &str, mut state: LineState, out: &mut Vec<Token>) -> LineState {
    const KEYWORDS: &[&str] = &[
        "async",
        "await",
        "break",
        "case",
        "catch",
        "class",
        "const",
        "continue",
        "debugger",
        "default",
        "delete",
        "do",
        "else",
        "export",
        "extends",
        "finally",
        "for",
        "from",
        "function",
        "if",
        "import",
        "in",
        "instanceof",
        "let",
        "new",
        "of",
        "return",
        "static",
        "super",
        "switch",
        "this",
        "throw",
        "try",
        "typeof",
        "var",
        "void",
        "while",
        "with",
        "yield",
    ];
    const CONSTS: &[&str] = &["true", "false", "null", "undefined", "NaN", "Infinity"];

    let b = line.as_bytes();
    let mut i = 0;

    if state.mode == MODE_BLOCK_COMMENT {
        let (end, depth) = scan_block_comment(line, 0, false, 1);
        push_tok(out, 0, end, TokenKind::Comment);
        i = end;
        if depth > 0 {
            return state;
        }
        state = LineState::initial();
    } else if state.mode == MODE_TEMPLATE_STRING {
        let (end, closed) = scan_quoted_string(line, 0, b'`', true, false, out);
        i = end;
        if !closed {
            return state;
        }
        state = LineState::initial();
    }

    while i < b.len() {
        if b[i] == b'/' && b.get(i + 1) == Some(&b'/') {
            push_tok(out, i, b.len(), TokenKind::Comment);
            return state;
        }
        if b[i] == b'/' && b.get(i + 1) == Some(&b'*') {
            let (end, depth) = scan_block_comment(line, i + 2, false, 1);
            push_tok(out, i, end, TokenKind::Comment);
            i = end;
            if depth > 0 {
                return LineState {
                    mode: MODE_BLOCK_COMMENT,
                    aux: 1,
                };
            }
            continue;
        }
        if b[i] == b'`' {
            let (end, closed) = scan_quoted_string(line, i, b'`', true, true, out);
            i = end;
            if !closed {
                return LineState {
                    mode: MODE_TEMPLATE_STRING,
                    aux: 0,
                };
            }
            continue;
        }
        if b[i] == b'"' || b[i] == b'\'' {
            let (end, _) = scan_quoted_string(line, i, b[i], true, true, out);
            i = end;
            continue;
        }
        if b[i].is_ascii_digit() {
            let end = scan_number(b, i);
            push_tok(out, i, end, TokenKind::Number);
            i = end;
            continue;
        }
        if is_ident_start(b[i]) || b[i] == b'$' {
            let start = i;
            i += 1;
            while i < b.len() && (is_ident_cont(b[i]) || b[i] == b'$') {
                i += 1;
            }
            let word = &line[start..i];
            if KEYWORDS.contains(&word) {
                push_tok(out, start, i, TokenKind::Keyword);
            } else if CONSTS.contains(&word) || is_upper_constant(word) {
                push_tok(out, start, i, TokenKind::Constant);
            } else if b.get(i) == Some(&b'(') {
                push_tok(out, start, i, TokenKind::Function);
            } else {
                push_tok(out, start, i, TokenKind::Normal);
            }
            continue;
        }
        let step = next_char_len(line, i);
        push_tok(out, i, i + step, classify_punct_or_op(b[i]));
        i += step;
    }
    state
}

fn is_asm_register(word: &str) -> bool {
    let lower_bytes = word.as_bytes();
    if matches!(
        word,
        "sp" | "SP"
            | "lr"
            | "LR"
            | "fp"
            | "FP"
            | "pc"
            | "PC"
            | "xzr"
            | "XZR"
            | "wzr"
            | "WZR"
            | "tpidr_el0"
            | "sctlr_el1"
            | "elr_el1"
            | "spsr_el1"
    ) {
        return true;
    }
    if lower_bytes.len() >= 2 && lower_bytes.len() <= 3 {
        let prefix = lower_bytes[0].to_ascii_lowercase();
        if matches!(
            prefix,
            b'x' | b'w' | b'v' | b'q' | b'd' | b's' | b'h' | b'r'
        ) && let Ok(num) = word[1..].parse::<u8>()
        {
            return num <= 31;
        }
    }
    false
}

fn is_asm_instruction(word: &str) -> bool {
    const INSTS: &[&str] = &[
        "add", "adds", "adr", "adrp", "and", "ands", "asr", "b", "b.eq", "b.ge", "b.gt", "b.hi",
        "b.hs", "b.le", "b.lo", "b.ls", "b.lt", "b.ne", "bic", "bl", "blr", "br", "brk", "cbnz",
        "cbz", "ccmp", "clz", "cmn", "cmp", "csel", "cset", "dmb", "dsb", "eor", "eret", "isb",
        "ldp", "ldr", "ldrb", "ldrh", "ldxr", "lsl", "lsr", "madd", "mov", "movk", "movn", "movz",
        "mrs", "msr", "msub", "mul", "mvn", "neg", "nop", "orr", "ret", "ror", "sbc", "sdiv",
        "sev", "stp", "str", "strb", "strh", "stxr", "sub", "subs", "svc", "tbnz", "tbz", "tst",
        "udiv", "wfe", "wfi",
    ];
    INSTS.iter().any(|&inst| inst.eq_ignore_ascii_case(word))
}

fn lex_asm(line: &str, mut state: LineState, out: &mut Vec<Token>) -> LineState {
    let b = line.as_bytes();
    let mut i = 0;

    if state.mode == MODE_BLOCK_COMMENT {
        let (end, depth) = scan_block_comment(line, 0, false, 1);
        push_tok(out, 0, end, TokenKind::Comment);
        i = end;
        if depth > 0 {
            return state;
        }
        state = LineState::initial();
    }

    while i < b.len() {
        if (b[i] == b'/' && b.get(i + 1) == Some(&b'/')) || b[i] == b';' {
            push_tok(out, i, b.len(), TokenKind::Comment);
            return state;
        }
        if b[i] == b'/' && b.get(i + 1) == Some(&b'*') {
            let (end, depth) = scan_block_comment(line, i + 2, false, 1);
            push_tok(out, i, end, TokenKind::Comment);
            i = end;
            if depth > 0 {
                return LineState {
                    mode: MODE_BLOCK_COMMENT,
                    aux: 1,
                };
            }
            continue;
        }
        if b[i] == b'"' || b[i] == b'\'' {
            let (end, _) = scan_quoted_string(line, i, b[i], true, true, out);
            i = end;
            continue;
        }
        // Immediate constant such as `#0x10` or `#42`.
        if b[i] == b'#'
            && b.get(i + 1)
                .is_some_and(|&c| c.is_ascii_digit() || c == b'-')
        {
            let start = i;
            let num_start = if b.get(i + 1) == Some(&b'-') {
                i + 2
            } else {
                i + 1
            };
            let end = scan_number(b, num_start);
            push_tok(out, start, end, TokenKind::Number);
            i = end;
            continue;
        }
        // Directive such as `.section`, `.global`.
        if b[i] == b'.' && b.get(i + 1).is_some_and(|&c| is_ident_start(c)) {
            let start = i;
            i += 1;
            while i < b.len() && (is_ident_cont(b[i]) || b[i] == b'.') {
                i += 1;
            }
            if b.get(i) == Some(&b':') {
                i += 1;
                push_tok(out, start, i, TokenKind::Function);
            } else {
                push_tok(out, start, i, TokenKind::Macro);
            }
            continue;
        }
        if b[i].is_ascii_digit() {
            let end = scan_number(b, i);
            push_tok(out, i, end, TokenKind::Number);
            i = end;
            continue;
        }
        if is_ident_start(b[i]) {
            let start = i;
            i += 1;
            while i < b.len() && (is_ident_cont(b[i]) || b[i] == b'.') {
                i += 1;
            }
            let word = &line[start..i];
            if b.get(i) == Some(&b':') {
                i += 1;
                push_tok(out, start, i, TokenKind::Function);
            } else if is_asm_register(word) {
                push_tok(out, start, i, TokenKind::Constant);
            } else if is_asm_instruction(word) {
                push_tok(out, start, i, TokenKind::Keyword);
            } else {
                push_tok(out, start, i, TokenKind::Normal);
            }
            continue;
        }
        let step = next_char_len(line, i);
        push_tok(out, i, i + step, classify_punct_or_op(b[i]));
        i += step;
    }
    state
}

fn classify_punct_or_op(b: u8) -> TokenKind {
    match b {
        b'(' | b')' | b'[' | b']' | b'{' | b'}' | b',' | b';' | b':' | b'.' => {
            TokenKind::Punctuation
        }
        b'+' | b'-' | b'*' | b'/' | b'%' | b'=' | b'!' | b'<' | b'>' | b'&' | b'|' | b'^'
        | b'~' | b'?' => TokenKind::Operator,
        _ => TokenKind::Normal,
    }
}

/// All selectable languages in display order for menus and pickers.
pub const ALL_LANGUAGES: [Language; 13] = [
    Language::Plain,
    Language::Rust,
    Language::Shell,
    Language::C,
    Language::Python,
    Language::Json,
    Language::Toml,
    Language::Config,
    Language::Markdown,
    Language::Html,
    Language::Css,
    Language::JavaScript,
    Language::Assembly,
];

/// Map a syntax [`TokenKind`] onto the active [`fe_theme::SyntaxColors`] palette.
pub fn token_color(
    kind: TokenKind,
    syntax: &fe_theme::SyntaxColors,
    colors: &fe_theme::Colors,
) -> fe_gfx::Color {
    match kind {
        TokenKind::Normal => syntax.text,
        TokenKind::Keyword => syntax.keyword,
        TokenKind::Type => syntax.type_name,
        TokenKind::String => syntax.string,
        TokenKind::Number => syntax.number,
        TokenKind::Comment => syntax.comment,
        TokenKind::Function => syntax.function,
        TokenKind::Operator | TokenKind::Punctuation => syntax.punctuation,
        TokenKind::Macro | TokenKind::Attribute => syntax.attribute,
        TokenKind::Constant => syntax.constant,
        TokenKind::Variable => colors.text,
        TokenKind::Tag => syntax.heading,
        TokenKind::Escape => syntax.constant,
    }
}

/// Number of lines between saved syntax state checkpoints.
const CHECKPOINT_STRIDE: usize = 128;

/// Maximum lines walked from the nearest valid checkpoint in a single frame
/// so 20 MB files remain responsive even after jumping straight to the end.
const MAX_CATCHUP_LINES: usize = 4096;

/// Incremental per-document syntax state cache.
///
/// Stores [`LineState`] checkpoints every 128 lines so tokenizing visible lines
/// costs O(visible) rather than scanning from line 0 on every frame.
#[derive(Clone, Debug, Default)]
pub struct SyntaxCache {
    language: Language,
    checkpoints: Vec<LineState>,
    sparse: BTreeMap<usize, LineState>,
    valid_lines: usize,
}

impl SyntaxCache {
    const MAX_SPARSE_ENTRIES: usize = 512;

    /// Creates an empty cache for `language`.
    pub fn new(language: Language) -> Self {
        Self {
            language,
            checkpoints: Vec::new(),
            sparse: BTreeMap::new(),
            valid_lines: 0,
        }
    }

    /// Changes the language and invalidates all cached checkpoints.
    pub fn set_language(&mut self, language: Language) {
        if self.language != language {
            self.language = language;
            self.invalidate_from(0);
        }
    }

    /// Returns the cached language.
    pub fn language(&self) -> Language {
        self.language
    }

    /// Invalidates cached line states starting at `line_idx`.
    pub fn invalidate_from(&mut self, line_idx: usize) {
        let keep_cp = line_idx / CHECKPOINT_STRIDE + usize::from(line_idx > 0);
        if self.checkpoints.len() > keep_cp {
            self.checkpoints.truncate(keep_cp);
        }
        self.sparse.retain(|&k, _| k < line_idx);
        self.valid_lines = self.valid_lines.min(line_idx);
    }

    fn insert_sparse(&mut self, line: usize, state: LineState) {
        if self.sparse.len() >= Self::MAX_SPARSE_ENTRIES
            && !self.sparse.contains_key(&line)
            && let Some(&oldest) = self.sparse.keys().next()
        {
            self.sparse.remove(&oldest);
        }
        self.sparse.insert(line, state);
    }

    /// Returns the [`LineState`] at the start of `target_line`, advancing
    /// checkpoints lazily from the nearest dense or sparse checkpoint using
    /// a single batched rope slice read.
    pub fn state_at_line(&mut self, buffer: &fe_ui::EditBuffer, target_line: usize) -> LineState {
        if self.language == Language::Plain || target_line == 0 {
            return LineState::initial();
        }
        if self.checkpoints.is_empty() {
            self.checkpoints.push(LineState::initial());
        }

        let cp_idx = target_line / CHECKPOINT_STRIDE;
        let last_cp = self.checkpoints.len().saturating_sub(1);
        let start_cp = cp_idx.min(last_cp);
        let mut line = start_cp * CHECKPOINT_STRIDE;
        let mut state = self.checkpoints[start_cp];

        if let Some((&sp_line, &sp_state)) = self.sparse.range(..=target_line).next_back()
            && sp_line > line
        {
            line = sp_line;
            state = sp_state;
        }

        if line == target_line {
            return state;
        }

        // Bound single-frame catch-up on huge files so jumping to line 300,000
        // never blocks the UI thread.
        if target_line.saturating_sub(line) > MAX_CATCHUP_LINES {
            line = target_line.saturating_sub(CHECKPOINT_STRIDE);
            state = LineState::initial();
        }

        if let (Some(r_start), Some(r_end)) = (
            buffer.line_range(line),
            buffer.line_range(target_line.saturating_sub(1)),
        ) {
            let chunk = buffer.slice_to_string(r_start.start..r_end.end);
            let mut scratch = Vec::new();
            for raw in chunk.split('\n') {
                if line >= target_line {
                    break;
                }
                let text = raw.strip_suffix('\r').unwrap_or(raw);
                scratch.clear();
                state = tokenize_line(self.language, text, state, &mut scratch);
                line += 1;
                if line.is_multiple_of(CHECKPOINT_STRIDE) {
                    let idx = line / CHECKPOINT_STRIDE;
                    if idx == self.checkpoints.len() {
                        self.checkpoints.push(state);
                    } else if idx < self.checkpoints.len() {
                        self.checkpoints[idx] = state;
                    } else {
                        self.insert_sparse(line, state);
                    }
                }
            }
        }
        self.insert_sparse(target_line, state);
        if target_line > self.valid_lines {
            self.valid_lines = target_line;
        }
        state
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_partition(line: &str, toks: &[Token]) {
        let mut cursor = 0usize;
        for t in toks {
            assert!(t.start < t.end, "empty token {t:?}");
            assert_eq!(t.start, cursor, "gap or overlap in {line:?}: {toks:?}");
            assert!(line.is_char_boundary(t.start));
            assert!(line.is_char_boundary(t.end));
            cursor = t.end;
        }
        assert_eq!(cursor, line.len(), "incomplete partition for {line:?}");
    }

    fn has_token(line: &str, toks: &[Token], needle: &str, kind: TokenKind) -> bool {
        toks.iter()
            .any(|t| t.kind == kind && &line[t.start..t.end] == needle)
    }

    #[test]
    fn language_detection_covers_all_12_languages() {
        assert_eq!(Language::from_path("src/main.rs"), Language::Rust);
        assert_eq!(Language::from_path("run.sh"), Language::Shell);
        assert_eq!(Language::from_path("main.c"), Language::C);
        assert_eq!(Language::from_path("app.py"), Language::Python);
        assert_eq!(Language::from_path("data.json"), Language::Json);
        assert_eq!(Language::from_path("Cargo.toml"), Language::Toml);
        assert_eq!(Language::from_path("/etc/ferrite.conf"), Language::Config);
        assert_eq!(Language::from_path("README.md"), Language::Markdown);
        assert_eq!(Language::from_path("index.html"), Language::Html);
        assert_eq!(Language::from_path("style.css"), Language::Css);
        assert_eq!(Language::from_path("index.js"), Language::JavaScript);
        assert_eq!(Language::from_path("boot.S"), Language::Assembly);
        assert_eq!(
            Language::from_first_line("#!/usr/bin/env python3"),
            Language::Python
        );
        assert_eq!(Language::from_first_line("#!/bin/sh"), Language::Shell);
    }

    #[test]
    fn rust_nested_comments_and_raw_strings() {
        let mut toks = Vec::new();
        let s1 = tokenize_line(
            Language::Rust,
            "/* outer /* inner */ still",
            LineState::initial(),
            &mut toks,
        );
        assert_partition("/* outer /* inner */ still", &toks);
        assert_eq!(toks.len(), 1);
        assert_eq!(toks[0].kind, TokenKind::Comment);

        let l2 = "comment */ let x: u32 = foo!(42);";
        let s2 = tokenize_line(Language::Rust, l2, s1, &mut toks);
        assert_partition(l2, &toks);
        assert_eq!(s2, LineState::initial());
        assert!(has_token(l2, &toks, "comment */", TokenKind::Comment));
        assert!(has_token(l2, &toks, "let", TokenKind::Keyword));
        assert!(has_token(l2, &toks, "u32", TokenKind::Type));
        assert!(has_token(l2, &toks, "foo!", TokenKind::Macro));
        assert!(has_token(l2, &toks, "42", TokenKind::Number));

        let r1 = "let s = r#\"line one";
        let sr = tokenize_line(Language::Rust, r1, LineState::initial(), &mut toks);
        assert_partition(r1, &toks);
        let r2 = "line two\"#; // done";
        let sr2 = tokenize_line(Language::Rust, r2, sr, &mut toks);
        assert_partition(r2, &toks);
        assert_eq!(sr2, LineState::initial());
        assert!(has_token(r2, &toks, "line two\"#", TokenKind::String));
        assert!(has_token(r2, &toks, "// done", TokenKind::Comment));
    }

    #[test]
    fn all_twelve_languages_tokenize_cleanly() {
        let samples: &[(Language, &str, &str, TokenKind)] = &[
            (Language::Rust, "pub fn main() {}", "fn", TokenKind::Keyword),
            (
                Language::Shell,
                "export FOO=$HOME # hi",
                "$HOME",
                TokenKind::Variable,
            ),
            (
                Language::C,
                "#include <stdio.h>",
                "#include",
                TokenKind::Macro,
            ),
            (
                Language::Python,
                "@staticmethod\n",
                "@staticmethod",
                TokenKind::Attribute,
            ),
            (
                Language::Json,
                "{\"key\": true, \"n\": 12}",
                "\"key\"",
                TokenKind::Variable,
            ),
            (Language::Toml, "[package]", "[package]", TokenKind::Tag),
            (
                Language::Config,
                "theme = core-dark # ok",
                "theme ",
                TokenKind::Variable,
            ),
            (Language::Markdown, "# Heading", "# Heading", TokenKind::Tag),
            (
                Language::Html,
                "<div class=\"a\">&amp;</div>",
                "div",
                TokenKind::Tag,
            ),
            (
                Language::Css,
                "  color: #3cc79a;",
                "color",
                TokenKind::Variable,
            ),
            (
                Language::JavaScript,
                "const x = `hi`;",
                "const",
                TokenKind::Keyword,
            ),
            (
                Language::Assembly,
                "_start: mov x0, #0x10",
                "x0",
                TokenKind::Constant,
            ),
        ];
        let mut toks = Vec::new();
        for &(lang, line, needle, kind) in samples {
            let line = line.trim_end_matches('\n');
            tokenize_line(lang, line, LineState::initial(), &mut toks);
            assert_partition(line, &toks);
            assert!(
                has_token(line, &toks, needle, kind),
                "missing {needle:?} ({kind:?}) in {lang:?}: {toks:?}"
            );
        }
    }

    #[test]
    fn multibyte_lines_keep_valid_char_boundaries() {
        let mut toks = Vec::new();
        let line = "let café = \"漢字\\n😀\"; // 日本語";
        tokenize_line(Language::Rust, line, LineState::initial(), &mut toks);
        assert_partition(line, &toks);
        assert!(has_token(line, &toks, "\\n", TokenKind::Escape));
    }

    #[test]
    fn from_first_line_handles_multibyte_utf8_at_byte_9() {
        assert_eq!(
            Language::from_first_line("aaaaaaa\u{2014}zzz"),
            Language::Plain
        );
        assert_eq!(Language::from_first_line("<!DOCTYPE html>"), Language::Html);
    }

    #[test]
    fn continuation_string_closes_at_column_zero() {
        let mut toks = Vec::new();
        let s1 = tokenize_line(
            Language::Shell,
            "msg=\"hello",
            LineState::initial(),
            &mut toks,
        );
        assert_eq!(s1.mode, MODE_DOUBLE_STRING);
        let s2 = tokenize_line(Language::Shell, "\" && echo ok", s1, &mut toks);
        assert_eq!(s2, LineState::initial());

        let j1 = tokenize_line(
            Language::JavaScript,
            "const x = `hi",
            LineState::initial(),
            &mut toks,
        );
        assert_eq!(j1.mode, MODE_TEMPLATE_STRING);
        let j2 = tokenize_line(Language::JavaScript, "` + 1;", j1, &mut toks);
        assert_eq!(j2, LineState::initial());
    }
}
