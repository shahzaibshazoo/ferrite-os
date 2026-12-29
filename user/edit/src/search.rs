//! Literal and regular-expression search and replacement over [`TextBuffer`].

use alloc::string::String;
use alloc::vec::Vec;
use fe_util::regex::{Flags, Regex};

use crate::buffer::TextBuffer;

/// Maximum matches kept in a single scan to keep huge files responsive.
pub const MAX_MATCHES: usize = 50_000;

/// Options controlling how a search query is compiled and matched.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SearchOptions {
    /// Treat the pattern as a regular expression.
    pub regex: bool,
    /// Match case sensitively.
    pub case_sensitive: bool,
}

/// A matched byte range inside the buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SearchMatch {
    /// Start byte offset in the buffer.
    pub start: usize,
    /// Exclusive end byte offset in the buffer.
    pub end: usize,
}

/// Compiled search pattern ready for matching and replacement expansion.
#[derive(Debug)]
pub struct CompiledQuery {
    pattern: String,
    options: SearchOptions,
    regex: Option<Regex>,
}

impl CompiledQuery {
    /// Compile a literal or regex pattern. Returns an error message when an
    /// invalid regular expression is supplied.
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
            Some(Regex::with_flags(pattern, flags).map_err(|e| alloc::format!("{e}"))?)
        } else {
            None
        };
        Ok(Self {
            pattern: String::from(pattern),
            options,
            regex,
        })
    }

    /// True if the pattern is empty.
    pub fn is_empty(&self) -> bool {
        self.pattern.is_empty()
    }

    /// Search options used to build this query.
    pub fn options(&self) -> SearchOptions {
        self.options
    }

    /// Raw pattern text.
    pub fn pattern(&self) -> &str {
        &self.pattern
    }

    /// Find all matches in `[start_line..end_line)` of `buffer`, up to `limit`.
    pub fn find_in_lines(
        &self,
        buffer: &TextBuffer,
        start_line: usize,
        end_line: usize,
        limit: usize,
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
            let (line_start, _) = buffer.line_range(line_idx);
            let line = buffer.line_text(line_idx);
            self.find_in_single_line(&line, line_start, needle_lower.as_deref(), limit, &mut out);
        }
        out
    }

    /// Find all matches across the entire buffer (capped at [`MAX_MATCHES`]).
    pub fn find_all(&self, buffer: &TextBuffer) -> Vec<SearchMatch> {
        self.find_in_lines(buffer, 0, buffer.line_count(), MAX_MATCHES)
    }

    /// Find all matches across the entire buffer (capped at [`MAX_MATCHES`]),
    /// also returning whether additional matches existed beyond the cap.
    pub fn find_all_with_truncated(&self, buffer: &TextBuffer) -> (Vec<SearchMatch>, bool) {
        let mut matches = self.find_in_lines(buffer, 0, buffer.line_count(), MAX_MATCHES + 1);
        let truncated = matches.len() > MAX_MATCHES;
        if truncated {
            matches.truncate(MAX_MATCHES);
        }
        (matches, truncated)
    }

    /// Find the next match starting at or after `from_byte`, wrapping around
    /// to the start of the buffer when `wrap` is true.
    pub fn find_next(
        &self,
        buffer: &TextBuffer,
        from_byte: usize,
        wrap: bool,
    ) -> Option<SearchMatch> {
        if self.pattern.is_empty() {
            return None;
        }
        let start_line = buffer.byte_to_line(from_byte);
        let total = buffer.line_count();
        let needle_lower = if !self.options.regex && !self.options.case_sensitive {
            Some(self.pattern.to_lowercase())
        } else {
            None
        };
        let mut tmp = Vec::new();

        for line_idx in start_line..total {
            tmp.clear();
            let (line_start, _) = buffer.line_range(line_idx);
            let line = buffer.line_text(line_idx);
            self.find_in_single_line(
                &line,
                line_start,
                needle_lower.as_deref(),
                MAX_MATCHES,
                &mut tmp,
            );
            for m in &tmp {
                if m.start >= from_byte {
                    return Some(*m);
                }
            }
        }
        if wrap {
            for line_idx in 0..=start_line.min(total.saturating_sub(1)) {
                tmp.clear();
                let (line_start, _) = buffer.line_range(line_idx);
                let line = buffer.line_text(line_idx);
                self.find_in_single_line(
                    &line,
                    line_start,
                    needle_lower.as_deref(),
                    MAX_MATCHES,
                    &mut tmp,
                );
                for m in &tmp {
                    if m.start < from_byte || line_idx < start_line {
                        return Some(*m);
                    }
                }
            }
        }
        None
    }

    /// Find the previous match strictly before `before_byte`, wrapping around
    /// to the end of the buffer when `wrap` is true.
    pub fn find_prev(
        &self,
        buffer: &TextBuffer,
        before_byte: usize,
        wrap: bool,
    ) -> Option<SearchMatch> {
        if self.pattern.is_empty() {
            return None;
        }
        let start_line = buffer.byte_to_line(before_byte);
        let total = buffer.line_count();
        let needle_lower = if !self.options.regex && !self.options.case_sensitive {
            Some(self.pattern.to_lowercase())
        } else {
            None
        };
        let mut tmp = Vec::new();

        for line_idx in (0..=start_line.min(total.saturating_sub(1))).rev() {
            tmp.clear();
            let (line_start, _) = buffer.line_range(line_idx);
            let line = buffer.line_text(line_idx);
            self.find_in_single_line(
                &line,
                line_start,
                needle_lower.as_deref(),
                MAX_MATCHES,
                &mut tmp,
            );
            for m in tmp.iter().rev() {
                if m.start < before_byte {
                    return Some(*m);
                }
            }
        }
        if wrap {
            for line_idx in (start_line..total).rev() {
                tmp.clear();
                let (line_start, _) = buffer.line_range(line_idx);
                let line = buffer.line_text(line_idx);
                self.find_in_single_line(
                    &line,
                    line_start,
                    needle_lower.as_deref(),
                    MAX_MATCHES,
                    &mut tmp,
                );
                if let Some(&m) = tmp.last() {
                    return Some(m);
                }
            }
        }
        None
    }

    /// Expand a replacement string for a specific match in `buffer`.
    ///
    /// In literal mode returns `template` unchanged. In regex mode expands
    /// `$1`, `${name}`, `$0`, `$&` and `$$` using the matched line's captures.
    pub fn preview_replacement(
        &self,
        buffer: &TextBuffer,
        matched: SearchMatch,
        template: &str,
    ) -> String {
        let Some(re) = &self.regex else {
            return String::from(template);
        };
        let line_idx = buffer.byte_to_line(matched.start);
        let (line_start, _) = buffer.line_range(line_idx);
        let line = buffer.line_text(line_idx);
        let rel_start = matched.start.saturating_sub(line_start).min(line.len());
        if let Some(caps) = re.captures_at(&line, rel_start)
            && let Some(whole) = caps.get(0)
            && whole.start() == rel_start
            && line_start + whole.end() == matched.end
        {
            let mut out = String::new();
            caps.expand(template, &mut out);
            return out;
        }
        String::from(template)
    }

    fn find_in_single_line(
        &self,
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
                out.push(SearchMatch {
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
                out.push(SearchMatch {
                    start: line_start + start,
                    end: line_start + end,
                });
                pos = end;
            }
        } else if let Some(needle) = needle_lower {
            if needle.is_empty() {
                return;
            }
            // Fast path when both line and needle are ASCII.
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
                        out.push(SearchMatch {
                            start: line_start + pos,
                            end: line_start + pos + nd.len(),
                        });
                        pos += nd.len();
                    } else {
                        pos += 1;
                    }
                }
            } else {
                // Unicode-safe case-insensitive search preserving original byte offsets.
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
                        out.push(SearchMatch {
                            start: line_start + start,
                            end: line_start + end,
                        });
                        ci += needle_chars.len();
                    } else {
                        ci += 1;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn literal_case_insensitive_and_sensitive() {
        let buf = TextBuffer::from_raw_str("Hello world\nhello WORLD\n");
        let q_ci = CompiledQuery::compile(
            "hello",
            SearchOptions {
                regex: false,
                case_sensitive: false,
            },
        )
        .unwrap();
        let all = q_ci.find_all(&buf);
        assert_eq!(all.len(), 2);
        assert_eq!(buf.slice(all[0].start, all[0].end), "Hello");
        assert_eq!(buf.slice(all[1].start, all[1].end), "hello");

        let q_cs = CompiledQuery::compile(
            "hello",
            SearchOptions {
                regex: false,
                case_sensitive: true,
            },
        )
        .unwrap();
        let all_cs = q_cs.find_all(&buf);
        assert_eq!(all_cs.len(), 1);
        assert_eq!(all_cs[0].start, 12);
    }

    #[test]
    fn regex_search_and_capture_preview() {
        let buf = TextBuffer::from_raw_str("date: 2026-12-28\nnext: 2027-01-02\n");
        let q = CompiledQuery::compile(
            r"(\d{4})-(\d{2})-(\d{2})",
            SearchOptions {
                regex: true,
                case_sensitive: true,
            },
        )
        .unwrap();
        let matches = q.find_all(&buf);
        assert_eq!(matches.len(), 2);
        assert_eq!(
            q.preview_replacement(&buf, matches[0], "$3/$2/$1"),
            "28/12/2026"
        );
        assert_eq!(
            q.preview_replacement(&buf, matches[1], "$3/$2/$1"),
            "02/01/2027"
        );
        assert_eq!(q.find_next(&buf, matches[0].end, true), Some(matches[1]));
        assert_eq!(q.find_next(&buf, matches[1].end, true), Some(matches[0]));
        assert_eq!(q.find_prev(&buf, matches[0].start, true), Some(matches[1]));
    }

    #[test]
    fn invalid_regex_returns_error() {
        let err = CompiledQuery::compile(
            "(unclosed",
            SearchOptions {
                regex: true,
                case_sensitive: false,
            },
        );
        assert!(err.is_err());
    }
}
