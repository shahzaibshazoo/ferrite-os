//! Literal and regular-expression search and replace over [`fe_ui::EditBuffer`].
//!
//! Operates line-by-line via [`EditBuffer::line_range`] and
//! [`EditBuffer::line_to_string`] so 20 MB buffers are never flattened into a
//! contiguous string during searching.

use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use fe_ui::{EditBuffer, Proxy};
use fe_ulib::sync::{Condvar, Mutex};
use fe_ulib::thread::{self, JoinHandle};
use fe_util::regex::{Flags, Regex};

/// Maximum matches kept in a single scan to keep huge files responsive.
pub const MAX_MATCHES: usize = 50_000;

/// Buffer byte threshold above which interactive searches run on a background worker thread.
pub const ASYNC_SEARCH_THRESHOLD: usize = 128 * 1024;

/// Options controlling how a search query is compiled and matched.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SearchOptions {
    /// Treat the pattern as a regular expression.
    pub regex: bool,
    /// Match case sensitively.
    pub case_sensitive: bool,
    /// Require word boundaries around matches.
    pub whole_word: bool,
}

/// A matched byte range inside an [`EditBuffer`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SearchMatch {
    /// Zero-based line index containing the match.
    pub line: usize,
    /// Start byte offset in the buffer.
    pub start: usize,
    /// Exclusive end byte offset in the buffer.
    pub end: usize,
}

/// Result of scanning a document for all matches.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SearchResults {
    /// Request generation identifier matching the latest query.
    pub generation: u64,
    /// All found matches in document order (capped at [`MAX_MATCHES`]).
    pub matches: Vec<SearchMatch>,
    /// True when more matches existed beyond [`MAX_MATCHES`].
    pub truncated: bool,
    /// Compile error message when the regular expression was invalid.
    pub error: Option<String>,
}

/// Compiled search pattern ready for matching and replacement expansion.
#[derive(Debug)]
pub struct CompiledQuery {
    pattern: String,
    options: SearchOptions,
    regex: Option<Regex>,
}

impl CompiledQuery {
    /// Compiles a literal or regular-expression pattern.
    pub fn compile(pattern: &str, options: SearchOptions) -> Result<Self, String> {
        if pattern.is_empty() {
            return Ok(Self {
                pattern: String::new(),
                options,
                regex: None,
            });
        }
        let regex = if options.regex {
            let flags = Flags {
                case_insensitive: !options.case_sensitive,
                multiline: true,
                dot_all: false,
            };
            Some(Regex::with_flags(pattern, flags).map_err(|e| format!("{e}"))?)
        } else {
            None
        };
        Ok(Self {
            pattern: String::from(pattern),
            options,
            regex,
        })
    }

    /// True when the pattern is empty.
    pub fn is_empty(&self) -> bool {
        self.pattern.is_empty()
    }

    /// Options used to compile this query.
    pub fn options(&self) -> SearchOptions {
        self.options
    }

    /// Raw pattern text.
    pub fn pattern(&self) -> &str {
        &self.pattern
    }

    /// Finds matches across lines `[start_line..end_line)` up to `limit`,
    /// optionally aborting early if `cancel` is set.
    pub fn find_in_lines(
        &self,
        buffer: &EditBuffer,
        start_line: usize,
        end_line: usize,
        limit: usize,
        cancel: Option<&AtomicBool>,
    ) -> Vec<SearchMatch> {
        let mut out = Vec::new();
        if self.pattern.is_empty() || limit == 0 {
            return out;
        }
        let end_line = end_line.min(buffer.line_count());
        let needle_lower = if !self.options.regex && !self.options.case_sensitive {
            Some(self.pattern.to_lowercase())
        } else {
            None
        };

        for line_idx in start_line..end_line {
            if out.len() >= limit {
                break;
            }
            if line_idx.is_multiple_of(512)
                && let Some(flag) = cancel
                && flag.load(Ordering::Relaxed)
            {
                break;
            }
            let Some(range) = buffer.line_range(line_idx) else {
                continue;
            };
            let Some(line) = buffer.line_to_string(line_idx) else {
                continue;
            };
            self.find_in_single_line(
                line_idx,
                &line,
                range.start,
                needle_lower.as_deref(),
                limit,
                &mut out,
            );
        }
        out
    }

    /// Finds all matches across the entire buffer (capped at [`MAX_MATCHES`]).
    pub fn find_all(&self, buffer: &EditBuffer) -> (Vec<SearchMatch>, bool) {
        self.find_all_cancellable(buffer, None)
    }

    /// Finds all matches across the buffer with optional cancellation flag.
    pub fn find_all_cancellable(
        &self,
        buffer: &EditBuffer,
        cancel: Option<&AtomicBool>,
    ) -> (Vec<SearchMatch>, bool) {
        let mut matches =
            self.find_in_lines(buffer, 0, buffer.line_count(), MAX_MATCHES + 1, cancel);
        let truncated = matches.len() > MAX_MATCHES;
        if truncated {
            matches.truncate(MAX_MATCHES);
        }
        (matches, truncated)
    }

    /// Finds the first match starting at or after `from_byte` (wrapping when `wrap` is true).
    pub fn find_next(
        &self,
        buffer: &EditBuffer,
        from_byte: usize,
        wrap: bool,
    ) -> Option<SearchMatch> {
        let (all, _) = self.find_all(buffer);
        if all.is_empty() {
            return None;
        }
        if let Some(m) = all.iter().find(|m| m.start >= from_byte) {
            return Some(*m);
        }
        if wrap { Some(all[0]) } else { None }
    }

    /// Finds the last match ending at or before `before_byte` (wrapping when `wrap` is true).
    pub fn find_prev(
        &self,
        buffer: &EditBuffer,
        before_byte: usize,
        wrap: bool,
    ) -> Option<SearchMatch> {
        let (all, _) = self.find_all(buffer);
        if all.is_empty() {
            return None;
        }
        if let Some(m) = all.iter().rev().find(|m| m.start < before_byte) {
            return Some(*m);
        }
        if wrap { all.last().copied() } else { None }
    }

    /// Expands a replacement template for `matched` (supporting `$0`, `$1`, `$&`, `$$` in regex mode).
    pub fn expand_replacement(
        &self,
        buffer: &EditBuffer,
        matched: SearchMatch,
        template: &str,
    ) -> String {
        let Some(re) = &self.regex else {
            return String::from(template);
        };
        let Some(range) = buffer.line_range(matched.line) else {
            return String::from(template);
        };
        let Some(line) = buffer.line_to_string(matched.line) else {
            return String::from(template);
        };
        let rel_start = matched.start.saturating_sub(range.start).min(line.len());
        if let Some(caps) = re.captures_at(&line, rel_start)
            && let Some(whole) = caps.get(0)
            && whole.start() == rel_start
            && range.start + whole.end() == matched.end
        {
            let mut out = String::new();
            caps.expand(template, &mut out);
            return out;
        }
        String::from(template)
    }

    fn find_in_single_line(
        &self,
        line_idx: usize,
        line: &str,
        line_start: usize,
        needle_lower: Option<&str>,
        limit: usize,
        out: &mut Vec<SearchMatch>,
    ) {
        if let Some(re) = &self.regex {
            for m in re.find_iter(line) {
                if out.len() >= limit {
                    break;
                }
                if self.options.whole_word && !is_word_bounded(line, m.start(), m.end()) {
                    continue;
                }
                out.push(SearchMatch {
                    line: line_idx,
                    start: line_start + m.start(),
                    end: line_start + m.end(),
                });
            }
            return;
        }

        if self.options.case_sensitive {
            let mut pos = 0usize;
            while pos <= line.len() && out.len() < limit {
                let Some(rel) = line[pos..].find(&self.pattern) else {
                    break;
                };
                let start = pos + rel;
                let end = start + self.pattern.len();
                if !self.options.whole_word || is_word_bounded(line, start, end) {
                    out.push(SearchMatch {
                        line: line_idx,
                        start: line_start + start,
                        end: line_start + end,
                    });
                    pos = end.max(start + 1);
                } else {
                    pos = next_char_boundary(line, start);
                }
            }
        } else if let Some(needle) = needle_lower {
            if needle.is_empty() {
                return;
            }
            if line.is_ascii() && needle.is_ascii() {
                let hay = line.as_bytes();
                let nd = needle.as_bytes();
                let mut pos = 0usize;
                while pos + nd.len() <= hay.len() && out.len() < limit {
                    if hay[pos..pos + nd.len()]
                        .iter()
                        .zip(nd.iter())
                        .all(|(a, b)| a.to_ascii_lowercase() == *b)
                    {
                        let end = pos + nd.len();
                        if !self.options.whole_word || is_word_bounded(line, pos, end) {
                            out.push(SearchMatch {
                                line: line_idx,
                                start: line_start + pos,
                                end: line_start + end,
                            });
                            pos = end;
                        } else {
                            pos += 1;
                        }
                    } else {
                        pos += 1;
                    }
                }
            } else {
                let chars: Vec<(usize, char)> = line.char_indices().collect();
                let needle_chars: Vec<char> = needle.chars().collect();
                let mut ci = 0usize;
                while ci + needle_chars.len() <= chars.len() && out.len() < limit {
                    let mut matched = true;
                    for (k, &nc) in needle_chars.iter().enumerate() {
                        let lc = chars[ci + k]
                            .1
                            .to_lowercase()
                            .next()
                            .unwrap_or(chars[ci + k].1);
                        if lc != nc {
                            matched = false;
                            break;
                        }
                    }
                    if matched {
                        let start = chars[ci].0;
                        let last = ci + needle_chars.len() - 1;
                        let end = chars[last].0 + chars[last].1.len_utf8();
                        if !self.options.whole_word || is_word_bounded(line, start, end) {
                            out.push(SearchMatch {
                                line: line_idx,
                                start: line_start + start,
                                end: line_start + end,
                            });
                            ci += needle_chars.len();
                        } else {
                            ci += 1;
                        }
                    } else {
                        ci += 1;
                    }
                }
            }
        }
    }
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn is_word_bounded(line: &str, start: usize, end: usize) -> bool {
    let left_ok = match line[..start].chars().next_back() {
        Some(c) => !is_word_char(c),
        None => true,
    };
    let right_ok = match line[end..].chars().next() {
        Some(c) => !is_word_char(c),
        None => true,
    };
    left_ok && right_ok
}

fn next_char_boundary(s: &str, idx: usize) -> usize {
    let mut i = idx.saturating_add(1);
    while i < s.len() && !s.is_char_boundary(i) {
        i += 1;
    }
    i
}

struct SearchJob {
    generation: u64,
    pattern: String,
    options: SearchOptions,
    snapshot: EditBuffer,
}

struct WorkerState {
    pending: Option<SearchJob>,
    latest: Option<SearchResults>,
    shutdown: bool,
}

/// Background worker thread executing document searches without blocking the UI.
pub struct SearchWorker {
    shared: Arc<(Mutex<WorkerState>, Condvar)>,
    cancel_flag: Arc<AtomicBool>,
    next_gen: AtomicU64,
    handle: Option<JoinHandle<()>>,
}

impl Default for SearchWorker {
    fn default() -> Self {
        Self::new(None)
    }
}

impl SearchWorker {
    /// Spawns a single reusable background search thread, waking `proxy` when results arrive.
    pub fn new(proxy: Option<Proxy>) -> Self {
        let shared = Arc::new((
            Mutex::new(WorkerState {
                pending: None,
                latest: None,
                shutdown: false,
            }),
            Condvar::new(),
        ));
        let cancel_flag = Arc::new(AtomicBool::new(false));
        let bg_shared = Arc::clone(&shared);
        let bg_cancel = Arc::clone(&cancel_flag);
        let handle = thread::Builder::new()
            .name(String::from("textedit-search"))
            .spawn(move || {
                loop {
                    let job = {
                        let mut guard = match bg_shared.0.lock() {
                            Ok(g) => g,
                            Err(p) => p.into_inner(),
                        };
                        while guard.pending.is_none() && !guard.shutdown {
                            guard = match bg_shared.1.wait(guard) {
                                Ok(g) => g,
                                Err(p) => p.into_inner(),
                            };
                        }
                        if guard.shutdown {
                            break;
                        }
                        bg_cancel.store(false, Ordering::SeqCst);
                        guard.pending.take()
                    };
                    let Some(job) = job else {
                        continue;
                    };
                    let result = match CompiledQuery::compile(&job.pattern, job.options) {
                        Ok(q) => {
                            let (matches, truncated) =
                                q.find_all_cancellable(&job.snapshot, Some(&bg_cancel));
                            SearchResults {
                                generation: job.generation,
                                matches,
                                truncated,
                                error: None,
                            }
                        }
                        Err(err) => SearchResults {
                            generation: job.generation,
                            matches: Vec::new(),
                            truncated: false,
                            error: Some(err),
                        },
                    };
                    let mut woke = false;
                    if !bg_cancel.load(Ordering::SeqCst) {
                        let mut guard = match bg_shared.0.lock() {
                            Ok(g) => g,
                            Err(p) => p.into_inner(),
                        };
                        if guard.pending.is_none() && !bg_cancel.load(Ordering::SeqCst) {
                            guard.latest = Some(result);
                            woke = true;
                        }
                    }
                    if woke && let Some(ref p) = proxy {
                        p.wake();
                    }
                }
            })
            .ok();

        Self {
            shared,
            cancel_flag,
            next_gen: AtomicU64::new(1),
            handle,
        }
    }

    /// Cancels any in-flight scan and schedules a new search job, returning its generation id.
    pub fn submit(&self, pattern: String, options: SearchOptions, snapshot: EditBuffer) -> u64 {
        let generation = self.next_gen.fetch_add(1, Ordering::SeqCst);
        let mut guard = match self.shared.0.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        self.cancel_flag.store(true, Ordering::SeqCst);
        guard.pending = Some(SearchJob {
            generation,
            pattern,
            options,
            snapshot,
        });
        guard.latest = None;
        self.shared.1.notify_one();
        generation
    }

    /// Takes the latest completed [`SearchResults`] if ready.
    pub fn poll(&self) -> Option<SearchResults> {
        let mut guard = match self.shared.0.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        guard.latest.take()
    }
}

impl Drop for SearchWorker {
    fn drop(&mut self) {
        {
            let mut guard = match self.shared.0.lock() {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
            self.cancel_flag.store(true, Ordering::SeqCst);
            guard.shutdown = true;
            guard.pending = None;
            self.shared.1.notify_all();
        }
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}
