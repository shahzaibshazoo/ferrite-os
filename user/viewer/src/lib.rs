//! Ferrite OS graphical image viewer (`user/viewer`).
//!
//! Opens PNG, JPEG, GIF (including multi-frame animations), BMP, QOI, and
//! PPM/PGM/PNM images with threaded decoding and folder preloading, fit and
//! actual-size views, smooth pointer-centered zoom, panning, lossless
//! rotation/flip, thumbnail strip, full screen, slideshow, information panel,
//! FreeDesktop trash deletion, wallpaper assignment, and atomic Save As.
#![no_std]
#![forbid(unsafe_code)]
#![warn(missing_docs)]

extern crate alloc;

pub mod app;
pub mod config;
pub mod ops;
pub mod worker;

pub use app::{LaunchArgs, ViewerApp};
pub use config::ViewerConfig;
pub use ops::{Orientation, ZoomMode};
