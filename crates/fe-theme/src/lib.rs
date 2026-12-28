//! Colours, icons, logo and wallpapers: how Ferrite looks.
#![no_std]
#![forbid(unsafe_code)]
#![warn(missing_docs)]

extern crate alloc;

mod contrast;
mod appicons;
mod icons;
mod metrics;
mod palette;
mod theme;

pub use appicons::{app_icon_color, app_icon_names, draw_app_icon};
pub use contrast::{readable_on, text_on};
pub use icons::{draw_icon, has_icon, icon_for_file, icon_names};
pub use metrics::{Metrics, motion};
pub use theme::*;
