//! Graphical text and source code editor for Ferrite OS (`textedit`).
#![no_std]
#![forbid(unsafe_code)]
#![warn(missing_docs)]

extern crate alloc;

pub mod app;
pub mod config;
pub mod document;
pub mod search;
pub mod storage;
pub mod syntax;

pub use app::{TextEditApp, TextEditOptions};
pub use config::{EditorConfig, LaunchArgs};
pub use document::{BracketPair, Document, count_words_buffer, wrap_line_ranges};
pub use search::{CompiledQuery, SearchMatch, SearchOptions, SearchResults, SearchWorker};
pub use storage::{
    DiskStamp, Encoding, LineEnding, LoadedFile, RecoveryEntry, atomic_save_buffer, decode_bytes,
    load_file, parse_recovery_file, remove_recovery_snapshot, scan_recovery_dir, stat_disk,
    write_recovery_snapshot,
};
pub use syntax::{ALL_LANGUAGES, Language, LineState, SyntaxCache, Token, TokenKind, token_color};
