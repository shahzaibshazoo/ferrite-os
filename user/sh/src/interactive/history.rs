//! Command history storage and search.
//!
//! Owned by Track 7. Embedded in [`crate::shell::Shell`] and queried by the
//! `history` builtin in Track 6.

use fe_ulib::prelude::*;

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

    /// Record a new command line in memory.
    pub fn push(&mut self, line: String) -> Result<(), String> {
        let _ = line;
        Err("history is not implemented yet".into())
    }

    /// Remove all recorded lines from memory.
    pub fn clear(&mut self) {
        self.entries.clear();
    }

    /// Load history lines from `path` (typically `~/.sh_history`).
    pub fn load(&mut self, path: &str) -> Result<(), String> {
        let _ = path;
        Err("history is not implemented yet".into())
    }

    /// Persist history lines to `path`.
    pub fn save(&self, path: &str) -> Result<(), String> {
        let _ = path;
        Err("history is not implemented yet".into())
    }

    /// Return indices of entries matching `prefix` from newest to oldest.
    pub fn search_prefix(&self, prefix: &str) -> Vec<usize> {
        let _ = prefix;
        Vec::new()
    }

    /// Return indices of entries containing `query` from newest to oldest.
    pub fn search_substr(&self, query: &str) -> Vec<usize> {
        let _ = query;
        Vec::new()
    }
}
