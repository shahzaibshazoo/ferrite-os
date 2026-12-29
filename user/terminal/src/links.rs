//! OSC 8 hyperlink lookup and plain-text URL detection for Ctrl+click opening.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use fe_term::Terminal;
use fe_ulib::process::Child;

/// Maximum number of background `open` helper handles kept before force-reaping finished ones.
const MAX_TRACKED_CHILDREN: usize = 32;

/// A clickable link span on a single terminal view row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DetectedLink {
    /// Zero-based view row.
    pub row: usize,
    /// Inclusive starting column.
    pub start_col: usize,
    /// Exclusive ending column.
    pub end_col: usize,
    /// Target URI or path.
    pub uri: String,
    /// True when the link came from an explicit OSC 8 escape sequence.
    pub explicit_osc8: bool,
}

/// Strategy for launching a clicked hyperlink (injectable for hermetic tests).
pub trait LinkOpener {
    /// Opens `uri` (for example via the desktop `open` tool).
    fn open(&mut self, uri: &str) -> core::result::Result<(), String>;
}

/// Default link opener that spawns `open <uri>` without blocking the UI thread
/// and reaps finished child processes so zombies never accumulate.
#[derive(Default)]
pub struct SystemLinkOpener {
    children: Vec<Child>,
}

impl SystemLinkOpener {
    /// Reaps any already-exited `open` helper processes without blocking.
    pub fn reap_finished(&mut self) {
        self.children
            .retain_mut(|child| matches!(child.try_wait(), Ok(None)));
    }
}

impl Drop for SystemLinkOpener {
    fn drop(&mut self) {
        self.reap_finished();
    }
}

impl LinkOpener for SystemLinkOpener {
    fn open(&mut self, uri: &str) -> core::result::Result<(), String> {
        validate_uri(uri)?;
        self.reap_finished();
        let mut cmd = fe_ulib::process::Command::new("open");
        cmd.arg("--").arg(uri);
        cmd.stdin(fe_ulib::process::Stdio::null());
        cmd.stdout(fe_ulib::process::Stdio::null());
        cmd.stderr(fe_ulib::process::Stdio::null());
        let child = cmd
            .spawn()
            .map_err(|e| format!("Could not open link '{uri}' ({e:?})."))?;
        if self.children.len() >= MAX_TRACKED_CHILDREN {
            self.reap_finished();
        }
        self.children.push(child);
        Ok(())
    }
}

/// Validates a link URI before passing it to an external launcher.
pub fn validate_uri(uri: &str) -> core::result::Result<(), String> {
    if uri.is_empty() || uri.len() > 2048 {
        return Err("Link address is empty or too long.".into());
    }
    if uri.chars().any(char::is_control) {
        return Err("Link address contains invalid control characters.".into());
    }
    let allowed: [&[u8]; 5] = [b"http://", b"https://", b"file://", b"ftp://", b"mailto:"];
    let bytes = uri.as_bytes();
    if !allowed.iter().any(|scheme| {
        bytes.len() > scheme.len()
            && bytes
                .get(..scheme.len())
                .is_some_and(|head| head.eq_ignore_ascii_case(scheme))
    }) {
        return Err("Only http, https, file, ftp, and mailto links can be opened.".into());
    }
    Ok(())
}

/// Finds an explicit OSC 8 hyperlink or plain-text URL covering `(row, col)` in `term`.
pub fn link_at(term: &Terminal, row: usize, col: usize) -> Option<DetectedLink> {
    if row >= term.rows() || col >= term.cols() {
        return None;
    }
    let view = term.view_row(row);
    let cells = view.cells();
    if cells.is_empty() {
        return None;
    }
    let mut probe_col = col.min(cells.len() - 1);
    if probe_col > 0 && cells[probe_col].is_spacer() {
        probe_col -= 1;
    }

    // 1. Explicit OSC 8 hyperlink on this cell.
    let link_id = cells[probe_col].style.link;
    if link_id != 0
        && let Some(uri) = term.hyperlink(link_id)
    {
        let mut start = probe_col;
        while start > 0 && cells[start - 1].style.link == link_id {
            start -= 1;
        }
        let mut end = probe_col + 1;
        while end < cells.len() && cells[end].style.link == link_id {
            end += 1;
        }
        return Some(DetectedLink {
            row,
            start_col: start,
            end_col: end,
            uri: uri.to_string(),
            explicit_osc8: true,
        });
    }

    // 2. Plain-text URL scan across the row.
    detect_row_urls(cells, row)
        .into_iter()
        .find(|link| probe_col >= link.start_col && probe_col < link.end_col)
}

/// Scans `cells` on `row` for plain-text URLs (`http://`, `https://`, `file://`, `ftp://`, `mailto:`).
pub fn detect_row_urls(cells: &[fe_term::Cell], row: usize) -> Vec<DetectedLink> {
    // Map byte offset in flattened string back to cell column.
    let mut text = String::with_capacity(cells.len());
    let mut byte_to_col: Vec<(usize, usize)> = Vec::with_capacity(cells.len());
    for (col, cell) in cells.iter().enumerate() {
        if cell.is_spacer() || cell.is_leading_spacer() {
            continue;
        }
        let byte_start = text.len();
        text.push(cell.ch);
        byte_to_col.push((byte_start, col));
    }

    let prefixes: [&[u8]; 5] = [b"https://", b"http://", b"file://", b"ftp://", b"mailto:"];
    let mut out = Vec::new();
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let matched = prefixes.iter().find(|p| {
            i + p.len() < bytes.len()
                && bytes
                    .get(i..i + p.len())
                    .is_some_and(|head| head.eq_ignore_ascii_case(p))
        });
        let Some(prefix) = matched else {
            // Advance by one full UTF-8 character so `i` always remains on a char boundary.
            let step = text[i..].chars().next().map_or(1, char::len_utf8);
            i += step;
            continue;
        };
        // Scan forward by characters until whitespace, box-drawing/delimiters, or control chars.
        let mut end = i + prefix.len();
        for (rel_off, ch) in text[i + prefix.len()..].char_indices() {
            let stop = ch.is_control()
                || ch.is_whitespace()
                || matches!(ch, '<' | '>' | '"' | '\'' | '`' | '|')
                || ('\u{2500}'..='\u{259F}').contains(&ch);
            if stop {
                end = i + prefix.len() + rel_off;
                break;
            }
            end = i + prefix.len() + rel_off + ch.len_utf8();
        }
        // Trim trailing sentence punctuation while keeping balanced parentheses.
        let trimmed_end = trim_url_end(&text[i..end]) + i;
        if trimmed_end > i + prefix.len() {
            let start_col = byte_offset_to_col(&byte_to_col, i);
            let last_col = byte_offset_to_col(&byte_to_col, trimmed_end.saturating_sub(1));
            let mut end_col = (last_col + 1).min(cells.len());
            if end_col < cells.len() && cells[end_col].is_spacer() {
                end_col += 1;
            }
            out.push(DetectedLink {
                row,
                start_col,
                end_col,
                uri: text[i..trimmed_end].to_string(),
                explicit_osc8: false,
            });
            i = trimmed_end;
            continue;
        }
        i = end.max(i + 1);
    }
    out
}

fn byte_offset_to_col(map: &[(usize, usize)], byte_idx: usize) -> usize {
    match map.binary_search_by_key(&byte_idx, |&(b, _)| b) {
        Ok(idx) => map[idx].1,
        Err(idx) => map[idx.saturating_sub(1)].1,
    }
}

fn trim_url_end(s: &str) -> usize {
    let mut end = s.len();
    while end > 0 {
        let Some(ch) = s[..end].chars().next_back() else {
            break;
        };
        match ch {
            '.' | ',' | ';' | ':' | '!' | '?' => end -= ch.len_utf8(),
            ')' => {
                let slice = &s[..end];
                let opens = slice.bytes().filter(|&b| b == b'(').count();
                let closes = slice.bytes().filter(|&b| b == b')').count();
                if closes > opens {
                    end -= 1;
                } else {
                    break;
                }
            }
            ']' => {
                let slice = &s[..end];
                let opens = slice.bytes().filter(|&b| b == b'[').count();
                let closes = slice.bytes().filter(|&b| b == b']').count();
                if closes > opens {
                    end -= 1;
                } else {
                    break;
                }
            }
            _ => break,
        }
    }
    end
}
