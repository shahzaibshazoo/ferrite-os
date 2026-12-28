//! 2D drawing on memory surfaces, without a GPU.
//!
//! A [`Surface`] is a rectangle of premultiplied `0xAARRGGBB` pixels, owned or
//! borrowed. A [`Canvas`] draws on it with a clip, a translation and a scale:
//! rectangles, rounded rectangles, ellipses, lines, paths, images, text masks
//! and soft shadows, all anti-aliased by exact area coverage.
//!
//! No function panics on negative, huge or NaN coordinates or on empty
//! surfaces.
//!
//! ```
//! use fe_gfx::{Color, Rect, Surface};
//! let mut screen = Surface::new(200, 100);
//! let mut canvas = screen.canvas();
//! canvas.clear(Color::hex(0xD5DBE1));
//! canvas.fill_round_rect(Rect::new(20, 20, 160, 60), 10.0, Color::hex(0xF7F9FB));
//! canvas.stroke_round_rect(Rect::new(20, 20, 160, 60), 10.0, 1.0, Color::hex(0xCCD4DC));
//! ```
#![no_std]
#![warn(missing_docs)]

extern crate alloc;

pub mod blur;
pub mod canvas;
pub mod color;
mod corners;
pub mod geom;
pub mod image;
pub mod paint;
pub mod path;
pub mod pixel;
mod raster;
pub mod region;
mod resample;
pub mod shadow;
pub mod stroke;
pub mod surface;
pub mod svg;

pub use canvas::{Canvas, Side};
pub use color::Color;
pub use geom::{Point, Rect, RectF};
pub use image::{Image, Mask, Rotation};
pub use paint::{BlendMode, ImagePaint, LinearGradient, Paint, RadialGradient};
pub use path::{Path, Radii, Verb};
pub use raster::FillRule;
pub use region::Region;
pub use shadow::{Shadow, ShadowCache};
pub use stroke::{Cap, Join, Stroke};
pub use surface::{MAX_DIMENSION, Surface};
pub use svg::{PathError, PathErrorKind};

/// Keeps the example in the README working.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct ReadMe;
