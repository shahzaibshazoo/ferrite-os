//! Small Markdown-subset parser for Ferrite OS Help pages.
//!
//! Supports:
//! - Headings (`#`, `##`, `###`)
//! - Paragraphs with inline `**bold**`, `*italic*`, `` `code` ``, and `[label](target)` links
//! - Bullet lists (`- ` / `* `) and numbered lists (`1. `)
//! - Fenced code blocks (` ``` `)
//! - Blockquotes (`> `)
//! - Pipe tables (`| a | b |` with `| --- | --- |` header separator)

use alloc::string::{String, ToString};
use alloc::vec::Vec;

/// Inline formatted span inside a paragraph, list item, or blockquote.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Inline {
    Text(String),
    Bold(String),
    Italic(String),
    Code(String),
    Link { label: String, target: String },
}

/// Top-level block element in a parsed help document.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Block {
    Heading {
        level: u8,
        text: String,
    },
    Paragraph(Vec<Inline>),
    BulletList(Vec<Vec<Inline>>),
    NumberedList(Vec<(u32, Vec<Inline>)>),
    CodeBlock {
        lang: String,
        code: String,
    },
    Blockquote(Vec<Inline>),
    Table {
        headers: Vec<String>,
        rows: Vec<Vec<String>>,
    },
}

/// Parsed help document.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Document {
    pub title: String,
    pub blocks: Vec<Block>,
    pub plain_text: String,
    pub headings: Vec<String>,
}

/// Parses Markdown source into structured blocks plus plain text for search indexing.
pub fn parse_markdown(src: &str) -> Document {
    let lines: Vec<&str> = src.lines().collect();
    let mut blocks = Vec::new();
    let mut title = String::new();
    let mut headings = Vec::new();
    let mut i = 0usize;

    while i < lines.len() {
        let line = lines[i];
        let trimmed = line.trim();
        if trimmed.is_empty() {
            i += 1;
            continue;
        }

        // Fenced code block
        if let Some(rest) = trimmed.strip_prefix("```") {
            let lang = rest.trim().to_string();
            i += 1;
            let mut code_lines = Vec::new();
            while i < lines.len() {
                if lines[i].trim().starts_with("```") {
                    i += 1;
                    break;
                }
                code_lines.push(lines[i]);
                i += 1;
            }
            blocks.push(Block::CodeBlock {
                lang,
                code: code_lines.join("\n"),
            });
            continue;
        }

        // Headings (#, ##, ###)
        if let Some((level, text)) = parse_heading(trimmed) {
            if level == 1 && title.is_empty() {
                title = text.clone();
            }
            headings.push(text.clone());
            blocks.push(Block::Heading { level, text });
            i += 1;
            continue;
        }

        // Blockquote (> ...)
        if trimmed.starts_with('>') {
            let mut q_lines = Vec::new();
            while i < lines.len() {
                let t = lines[i].trim();
                if let Some(rest) = t.strip_prefix('>') {
                    q_lines.push(rest.trim());
                    i += 1;
                } else {
                    break;
                }
            }
            let joined = q_lines.join(" ");
            blocks.push(Block::Blockquote(parse_inlines(&joined)));
            continue;
        }

        // Pipe table (header row + separator row)
        if trimmed.starts_with('|')
            && i + 1 < lines.len()
            && is_table_separator(lines[i + 1].trim())
        {
            let headers = split_table_row(trimmed);
            i += 2;
            let mut rows = Vec::new();
            while i < lines.len() {
                let t = lines[i].trim();
                if t.starts_with('|') && t.contains('|') {
                    let mut row = split_table_row(t);
                    while row.len() < headers.len() {
                        row.push(String::new());
                    }
                    row.truncate(headers.len());
                    rows.push(row);
                    i += 1;
                } else {
                    break;
                }
            }
            blocks.push(Block::Table { headers, rows });
            continue;
        }

        // Bullet list (- or * followed by space)
        if is_bullet_line(trimmed) {
            let mut items = Vec::new();
            while i < lines.len() {
                let t = lines[i].trim();
                if let Some(item_text) = strip_bullet(t) {
                    items.push(parse_inlines(item_text));
                    i += 1;
                } else {
                    break;
                }
            }
            blocks.push(Block::BulletList(items));
            continue;
        }

        // Numbered list (1. ...)
        if parse_numbered_line(trimmed).is_some() {
            let mut items = Vec::new();
            while i < lines.len() {
                let t = lines[i].trim();
                if let Some((num, rest)) = parse_numbered_line(t) {
                    items.push((num, parse_inlines(rest)));
                    i += 1;
                } else {
                    break;
                }
            }
            blocks.push(Block::NumberedList(items));
            continue;
        }

        // Paragraph: collect contiguous non-special lines
        let mut p_lines = Vec::new();
        while i < lines.len() {
            let t = lines[i].trim();
            if t.is_empty()
                || t.starts_with("```")
                || parse_heading(t).is_some()
                || t.starts_with('>')
                || is_bullet_line(t)
                || parse_numbered_line(t).is_some()
                || (t.starts_with('|')
                    && i + 1 < lines.len()
                    && is_table_separator(lines[i + 1].trim()))
            {
                break;
            }
            p_lines.push(t);
            i += 1;
        }
        let joined = p_lines.join(" ");
        blocks.push(Block::Paragraph(parse_inlines(&joined)));
    }

    let plain_text = flatten_blocks(&blocks);
    Document {
        title,
        blocks,
        plain_text,
        headings,
    }
}

/// Converts a slice of inline spans into plain readable text.
pub fn inlines_to_plain(inlines: &[Inline]) -> String {
    let mut out = String::new();
    for sp in inlines {
        match sp {
            Inline::Text(s) | Inline::Bold(s) | Inline::Italic(s) | Inline::Code(s) => {
                out.push_str(s);
            }
            Inline::Link { label, .. } => out.push_str(label),
        }
    }
    out
}

/// Extracts all internal link targets `(label, slug)` present in a slice of inline spans.
pub fn extract_links(inlines: &[Inline]) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for sp in inlines {
        if let Inline::Link { label, target } = sp {
            let slug = target
                .trim()
                .trim_end_matches(".md")
                .trim_start_matches("./")
                .to_string();
            out.push((label.clone(), slug));
        }
    }
    out
}

fn parse_heading(trimmed: &str) -> Option<(u8, String)> {
    if let Some(rest) = trimmed.strip_prefix("### ") {
        Some((3, rest.trim().to_string()))
    } else if let Some(rest) = trimmed.strip_prefix("## ") {
        Some((2, rest.trim().to_string()))
    } else {
        trimmed
            .strip_prefix("# ")
            .map(|rest| (1, rest.trim().to_string()))
    }
}

fn is_bullet_line(trimmed: &str) -> bool {
    trimmed.starts_with("- ") || trimmed.starts_with("* ")
}

fn strip_bullet(trimmed: &str) -> Option<&str> {
    trimmed
        .strip_prefix("- ")
        .or_else(|| trimmed.strip_prefix("* "))
        .map(str::trim)
}

fn parse_numbered_line(trimmed: &str) -> Option<(u32, &str)> {
    let dot = trimmed.find(". ")?;
    if dot == 0 || dot > 4 {
        return None;
    }
    let num_str = &trimmed[..dot];
    if !num_str.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let num = num_str.parse::<u32>().ok()?;
    Some((num, trimmed[dot + 2..].trim()))
}

fn is_table_separator(trimmed: &str) -> bool {
    if !trimmed.starts_with('|') {
        return false;
    }
    let cells = split_table_row(trimmed);
    !cells.is_empty()
        && cells
            .iter()
            .all(|c| !c.is_empty() && c.bytes().all(|b| matches!(b, b'-' | b':' | b' ')))
}

fn split_table_row(trimmed: &str) -> Vec<String> {
    let without_prefix = trimmed.strip_prefix('|').unwrap_or(trimmed);
    let inner = without_prefix.strip_suffix('|').unwrap_or(without_prefix);
    inner
        .split('|')
        .map(|cell| cell.trim().to_string())
        .collect()
}

/// Parses inline Markdown spans (`**bold**`, `*italic*`, `` `code` ``, `[label](target)`).
pub fn parse_inlines(text: &str) -> Vec<Inline> {
    let mut out = Vec::new();
    let mut buf = String::new();
    let bytes = text.as_bytes();
    let mut i = 0usize;

    let flush = |buf: &mut String, out: &mut Vec<Inline>| {
        if !buf.is_empty() {
            out.push(Inline::Text(core::mem::take(buf)));
        }
    };

    while i < bytes.len() {
        // Inline code: `...`
        if bytes[i] == b'`'
            && let Some(rel_end) = text[i + 1..].find('`')
        {
            flush(&mut buf, &mut out);
            let inner = &text[i + 1..i + 1 + rel_end];
            out.push(Inline::Code(inner.to_string()));
            i += rel_end + 2;
            continue;
        }

        // Bold: **...**
        if i + 1 < bytes.len()
            && bytes[i] == b'*'
            && bytes[i + 1] == b'*'
            && let Some(rel_end) = text[i + 2..].find("**")
        {
            flush(&mut buf, &mut out);
            let inner = &text[i + 2..i + 2 + rel_end];
            out.push(Inline::Bold(inner.to_string()));
            i += rel_end + 4;
            continue;
        }

        // Link: [label](target) — reject nested/unclosed brackets inside label
        if bytes[i] == b'['
            && let Some(close_br) = text[i + 1..].find("](")
        {
            let label = &text[i + 1..i + 1 + close_br];
            if !label.contains('[') && !label.contains(']') {
                let target_start = i + 1 + close_br + 2;
                if let Some(close_pa) = text[target_start..].find(')') {
                    flush(&mut buf, &mut out);
                    let target = &text[target_start..target_start + close_pa];
                    out.push(Inline::Link {
                        label: label.to_string(),
                        target: target.to_string(),
                    });
                    i = target_start + close_pa + 1;
                    continue;
                }
            }
        }

        // Italic: *...*
        if bytes[i] == b'*'
            && (i + 1 < bytes.len() && bytes[i + 1] != b' ')
            && let Some(rel_end) = text[i + 1..].find('*')
            && rel_end > 0
        {
            flush(&mut buf, &mut out);
            let inner = &text[i + 1..i + 1 + rel_end];
            out.push(Inline::Italic(inner.to_string()));
            i += rel_end + 2;
            continue;
        }

        let ch = text[i..].chars().next().unwrap();
        buf.push(ch);
        i += ch.len_utf8();
    }
    flush(&mut buf, &mut out);
    out
}

fn flatten_blocks(blocks: &[Block]) -> String {
    let mut parts = Vec::new();
    for b in blocks {
        match b {
            Block::Heading { text, .. } => parts.push(text.clone()),
            Block::Paragraph(inlines) | Block::Blockquote(inlines) => {
                parts.push(inlines_to_plain(inlines));
            }
            Block::BulletList(items) => {
                for it in items {
                    parts.push(inlines_to_plain(it));
                }
            }
            Block::NumberedList(items) => {
                for (_, it) in items {
                    parts.push(inlines_to_plain(it));
                }
            }
            Block::CodeBlock { code, .. } => parts.push(code.clone()),
            Block::Table { headers, rows } => {
                parts.push(headers.join(" "));
                for r in rows {
                    parts.push(r.join(" "));
                }
            }
        }
    }
    parts.join("\n")
}
