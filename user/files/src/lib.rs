//! Graphical file manager for Ferrite OS built on `fe-ui`, `fe-ulib`, and `fe-image`.
#![no_std]
#![forbid(unsafe_code)]
#![warn(missing_docs)]

extern crate alloc;

#[cfg(test)]
extern crate std;

pub mod app;
pub mod config;
pub mod model;
pub mod ops;
pub mod thumbs;

pub use app::{FileOpener, FilesApp, FilesAppOptions, SystemFileOpener};
pub use config::{FilesConfig, LaunchArgs, SortColumn, ViewMode};
pub use model::{DiskPlace, FileEntry, Place, PlaceKind};
pub use ops::{ConflictChoice, ConflictPrompt, OpKind, OpManager, OpProgress, TrashEntry};
pub use thumbs::ThumbCache;
