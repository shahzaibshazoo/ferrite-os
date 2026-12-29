//! Terminal emulator application for Ferrite OS built on `fe-term`, `fe-ulib`, and `fe-ui`.
#![no_std]
#![forbid(unsafe_code)]
#![warn(missing_docs)]

extern crate alloc;

#[cfg(test)]
extern crate std;

pub mod app;
pub mod config;
pub mod links;
pub mod palette;
pub mod render;
pub mod session;

pub use app::{TerminalApp, TerminalAppOptions};
pub use config::{LaunchArgs, TerminalConfig};
pub use links::{DetectedLink, LinkOpener, SystemLinkOpener};
pub use palette::ColorScheme;
pub use render::{CellGeometry, RenderMetrics, RowRenderer};
pub use session::{MockSession, PtySession, SessionConfig, TabSession};
