//! Command history storage and search.
//!
//! Owned by Track 7. Embedded in [`crate::shell::Shell`] and queried by the
//! `history` builtin in Track 6.

use fe_ulib::io::Write;
use fe_ulib::prelude::*;
use fe_ulib::{Errno, fs, path, rand};

/// Default maximum number of stored history lines.
pub const DEFAULT_MAX_ENTRIES: usize = 1000;

/// Stored interactive command lines.
#[derive(Debug, Clone)]
pub struct History {
    entries: Vec<String>,
    max_entries: usize,
}

impl Default for History {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_ENTRIES)
    }
}

/// Parsed `HISTCONTROL` options.
#[derive(Debug, Clone, Copy, Default)]
struct HistControl {
    ignore_space: bool,
    ignore_dups: bool,
    erase_dups: bool,
}

impl HistControl {
    fn parse(spec: Option<&str>) -> Self {
        let Some(spec) = spec else {
            return Self {
                ignore_space: false,
                ignore_dups: true,
                erase_dups: false,
            };
        };
        let mut ctrl = Self::default();
        for part in spec.split(':') {
            match part.trim() {
                "ignorespace" => ctrl.ignore_space = true,
                "ignoredups" => ctrl.ignore_dups = true,
                "ignoreboth" => {
                    ctrl.ignore_space = true;
                    ctrl.ignore_dups = true;
                }
                "erasedups" => ctrl.erase_dups = true,
                _ => {}
            }
        }
        ctrl
    }
}

fn encode_entry(entry: &str) -> String {
    let mut out = String::with_capacity(entry.len());
    for ch in entry.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            _ => out.push(ch),
        }
    }
    out
}

fn decode_entry(line: &str) -> String {
    let line = line.strip_suffix('\r').unwrap_or(line);
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        match chars.next() {
            Some('\\') => out.push('\\'),
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
            None => out.push('\\'),
        }
    }
    out
}

impl History {
    /// Create an empty history buffer with capacity limit `max_entries`.
    pub fn new(max_entries: usize) -> Self {
        Self {
            entries: Vec::new(),
            max_entries,
        }
    }

    /// Maximum number of entries retained.
    pub fn max_entries(&self) -> usize {
        self.max_entries
    }

    /// Update the maximum number of retained entries, trimming the oldest if
    /// needed.
    pub fn set_max_entries(&mut self, max_entries: usize) {
        self.max_entries = max_entries;
        self.trim_to_limit();
    }

    /// All recorded lines from oldest to newest.
    pub fn entries(&self) -> &[String] {
        &self.entries
    }

    /// Number of recorded lines.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// True if no lines are recorded.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Fetch a line by 0-based index.
    pub fn get(&self, index: usize) -> Option<&str> {
        self.entries.get(index).map(String::as_str)
    }

    /// Record a new command line in memory, skipping empty lines and
    /// consecutive duplicates.
    pub fn push(&mut self, line: String) -> Result<(), String> {
        self.push_with_control(line, None)
    }

    /// Record a new command line applying colon-separated `HISTCONTROL` rules
    /// (`ignorespace`, `ignoredups`, `ignoreboth`, `erasedups`).
    pub fn push_with_control(
        &mut self,
        line: String,
        histcontrol: Option<&str>,
    ) -> Result<(), String> {
        if self.max_entries == 0 || line.trim().is_empty() {
            return Ok(());
        }
        let ctrl = HistControl::parse(histcontrol);
        if ctrl.ignore_space && line.starts_with(' ') {
            return Ok(());
        }
        if ctrl.ignore_dups && self.entries.last().is_some_and(|last| last == &line) {
            return Ok(());
        }
        if ctrl.erase_dups {
            self.entries.retain(|existing| existing != &line);
        }
        self.entries.push(line);
        self.trim_to_limit();
        Ok(())
    }

    /// Remove all recorded lines from memory.
    pub fn clear(&mut self) {
        self.entries.clear();
    }

    /// Load history lines from `path` (typically `~/.sh_history`).
    ///
    /// Lines containing invalid UTF-8 bytes are skipped so a single corrupt
    /// entry does not discard the rest of the history file.
    pub fn load(&mut self, path: &str) -> Result<(), String> {
        let bytes = fs::read(path).map_err(|e| format!("{path}: {e}"))?;
        if self.max_entries == 0 {
            self.entries.clear();
            return Ok(());
        }
        for raw_bytes in bytes.split(|&b| b == b'\n') {
            if raw_bytes.is_empty() || raw_bytes == b"\r" {
                continue;
            }
            let Ok(raw_line) = core::str::from_utf8(raw_bytes) else {
                continue;
            };
            let decoded = decode_entry(raw_line);
            if !decoded.trim().is_empty() {
                self.entries.push(decoded);
            }
        }
        self.trim_to_limit();
        Ok(())
    }

    /// Persist history lines to `path` atomically with mode `0600` without
    /// following symbolic links.
    pub fn save(&self, path: &str) -> Result<(), String> {
        match fs::symlink_metadata(path) {
            Ok(meta) if meta.is_symlink() => return Err(format!("{path}: {}", Errno::ELOOP)),
            Ok(meta) if meta.is_dir() => return Err(format!("{path}: {}", Errno::EISDIR)),
            Ok(meta) if !meta.is_file() => return Err(format!("{path}: {}", Errno::EINVAL)),
            Ok(_) | Err(Errno::ENOENT) => {}
            Err(e) => return Err(format!("{path}: {e}")),
        }

        let mut out = String::new();
        for entry in &self.entries {
            out.push_str(&encode_entry(entry));
            out.push('\n');
        }

        let name = path::file_name(path).ok_or_else(|| format!("{path}: {}", Errno::EINVAL))?;
        let directory = match path::parent(path) {
            Some("") | None => ".",
            Some(d) => d,
        };
        let mut keep = name
            .len()
            .min(fe_ulib::abi::fs::NAME_MAX.saturating_sub(32));
        while !name.is_char_boundary(keep) {
            keep -= 1;
        }
        let (tmp_path, mut file) = loop {
            let candidate = path::join(
                directory,
                &format!(".{}.{:016x}.tmp", &name[..keep], rand::u64()),
            );
            match fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&candidate)
            {
                Ok(file) => break (candidate, file),
                Err(Errno::EEXIST) => {}
                Err(e) => return Err(format!("{path}: {e}")),
            }
        };

        let result = (|| -> fe_ulib::Result<()> {
            file.write_all(out.as_bytes())?;
            match fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o600)) {
                Ok(()) | Err(Errno::EOPNOTSUPP) => {}
                Err(e) => return Err(e),
            }
            file.sync_all()?;
            fs::rename(&tmp_path, path)
        })();
        if let Err(e) = result {
            let _ = fs::remove_file(&tmp_path);
            return Err(format!("{path}: {e}"));
        }
        if let Ok(dir) = fs::File::open(directory) {
            let _ = dir.sync_all();
        }
        Ok(())
    }

    /// Return indices of entries matching `prefix` from newest to oldest.
    pub fn search_prefix(&self, prefix: &str) -> Vec<usize> {
        self.entries
            .iter()
            .enumerate()
            .rev()
            .filter_map(|(idx, entry)| entry.starts_with(prefix).then_some(idx))
            .collect()
    }

    /// Return indices of entries containing `query` from newest to oldest.
    pub fn search_substr(&self, query: &str) -> Vec<usize> {
        self.entries
            .iter()
            .enumerate()
            .rev()
            .filter_map(|(idx, entry)| entry.contains(query).then_some(idx))
            .collect()
    }

    /// Return the single-line suffix of the most recent history entry starting
    /// with `prefix`, for inline dim autosuggestions.
    pub fn suggest(&self, prefix: &str) -> Option<&str> {
        if prefix.is_empty() || prefix.contains('\n') {
            return None;
        }
        for entry in self.entries.iter().rev() {
            if let Some(rest) = entry.strip_prefix(prefix) {
                let single_line = rest.split('\n').next().unwrap_or("");
                if !single_line.is_empty() {
                    return Some(single_line);
                }
            }
        }
        None
    }

    fn trim_to_limit(&mut self) {
        if self.entries.len() > self.max_entries {
            let excess = self.entries.len() - self.max_entries;
            self.entries.drain(..excess);
        }
    }
}
