//! Colours, icons, logo and wallpapers: how Ferrite looks.
//!
//! [`Theme`] holds every colour, size and text style. [`draw_icon`],
//! [`draw_app_icon`] and [`draw_logo`] draw onto an `fe-gfx` canvas,
//! [`pointer()`] renders mouse pointers and [`Wallpaper`] computes backgrounds.
//! The `README.md` of the crate tells which colour goes on which.
#![no_std]
#![forbid(unsafe_code)]
#![warn(missing_docs)]

extern crate alloc;

mod appicons;
mod contrast;
mod icons;
mod logo;
mod metrics;
mod palette;
mod pointer;
mod theme;
mod wallpaper;

pub use appicons::{app_icon_color, app_icon_names, draw_app_icon};
pub use contrast::{readable_on, text_on};
pub use icons::{draw_icon, has_icon, icon_for_file, icon_names};
pub use logo::{LogoColors, LogoStyle, draw_logo, draw_logo_lockup, draw_wordmark, wordmark_width};
pub use metrics::{Metrics, motion};
pub use pointer::{POINTER_SIZE, Pointer, PointerShape, pointer};
pub use theme::*;
pub use wallpaper::{Wallpaper, WallpaperColors, WallpaperPainter};

/// Side in surface pixels of the largest square that fits a logical rectangle,
/// or `None` when there is nothing to draw.
fn pixel_side(rect: fe_gfx::RectF, scale: f32, smallest: f32, largest: f32) -> Option<f32> {
    // `min` alone would ignore a NaN and give the other value.
    if rect.is_empty()
        || !rect.x.is_finite()
        || !rect.y.is_finite()
        || !rect.w.is_finite()
        || !rect.h.is_finite()
        || !scale.is_finite()
        || scale <= 0.0
    {
        return None;
    }
    let side = libm::roundf(rect.w.min(rect.h) * scale);
    (side.is_finite() && side >= smallest).then(|| side.min(largest))
}

/// Keeps the example in the README working.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct ReadMe;
