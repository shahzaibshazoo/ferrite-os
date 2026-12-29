//! OSC 8 hyperlink lookup and plain-text URL detection for Ctrl+click opening.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use fe_term::Terminal;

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

/// Default link opener that spawns `open <uri>` without blocking the UI thread.
#[derive(Default)]
pub struct SystemLinkOpener;

impl LinkOpener for SystemLinkOpener {
    fn open(&mut self, uri: &str) -> core::result::Result<(), String> {
        validate_uri(uri)?;
        let mut cmd = fe_ulib::process::Command::new("open");
        cmd.arg("--").arg(uri);
        cmd.stdin(fe_ulib::process::Stdio::null());
        cmd.stdout(fe_ulib::process::Stdio::null());
        cmd.stderr(fe_ulib::process::Stdio::null());
        cmd.spawn()
            .map(|_| ())
            .map_err(|e| format!("Could not open link '{uri}' ({e:?})."))
    }
}

/// Validates a link URI before passing it to an external launcher.
pub fn validate_uri(uri: &str) -> core::result::Result<(), String> {
    if uri.is_empty() || uri.len() > 2048 {
        return Err("Link address is empty or too long.".into());
    }
    if uri.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err("Link address contains invalid control characters.".into());
    }
    let allowed = ["http://", "https://", "file://", "ftp://", "mailto:"];
    if !allowed
        .iter()
        .any(|scheme| uri.len() > scheme.len() && uri[..scheme.len()].eq_ignore_ascii_case(scheme))
    {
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
    // Map character index in flattened string back to cell column.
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

    let prefixes = ["https://", "http://", "file://", "ftp://", "mailto:"];
    let mut out = Vec::new();
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let matched = prefixes
            .iter()
            .find(|p| i + p.len() < bytes.len() && text[i..i + p.len()].eq_ignore_ascii_case(p));
        let Some(prefix) = matched else {
            i += 1;
            continue;
        };
        let mut end = i + prefix.len();
        while end < bytes.len() {
            let b = bytes[end];
            if b <= b' ' || matches!(b, b'<' | b'>' | b'"' | b'\'' | b'`' | b'|') {
                break;
            }
            end += 1;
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
        i = end;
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
        let last = s.as_bytes()[end - 1];
        match last {
            b'.' | b',' | b';' | b':' | b'!' | b'?' => end -= 1,
            b')' => {
                let slice = &s[..end];
                let opens = slice.bytes().filter(|&b| b == b'(').count();
                let closes = slice.bytes().filter(|&b| b == b')').count();
                if closes > opens {
                    end -= 1;
                } else {
                    break;
                }
            }
            b']' => {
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
