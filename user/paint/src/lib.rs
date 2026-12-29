//! Ferrite OS graphical drawing application (`paint`).
//!
//! Pure-Rust `#![no_std]` (`alloc`) raster editor built on `fe-ui`, `fe-image`,
//! `fe-font`, and `fe-theme` with dirty-rect partial processing, bounded-memory
//! patch undo/redo, 12 drawing tools, selection operations, and non-blocking I/O.

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

pub mod app;
pub mod canvas;
pub mod config;
pub mod worker;

pub use app::{PaintApp, PaintOptions};
pub use canvas::{
    Anchor, ColorSample, DEFAULT_HISTORY_BUDGET, HistoryStats, MAX_CANVAS_PIXELS, MAX_CANVAS_SIDE,
    PaintCanvas, RectI, SelectionClipboard, ShapeMode, Tool,
};
pub use config::{LaunchArgs, PaintConfig, default_config_path};
pub use worker::{IoOutcome, IoTask, PaintWorker};
