//! Read only pixel images and coverage masks.

use crate::geom::Rect;
use crate::resample::Resampler;
use crate::surface::{Surface, fits};

/// Rotation in quarter turns, clockwise.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Rotation {
    /// Not rotated.
    #[default]
    R0,
    /// A quarter turn clockwise.
    R90,
    /// Half a turn.
    R180,
    /// A quarter turn anticlockwise.
    R270,
}

impl Rotation {
    /// Width and height of an image after this rotation.
    pub fn size(self, width: i32, height: i32) -> (i32, i32) {
        match self {
            Rotation::R0 | Rotation::R180 => (width, height),
            Rotation::R90 | Rotation::R270 => (height, width),
        }
    }
}

/// A borrowed image of premultiplied `0xAARRGGBB` pixels.
#[derive(Clone, Copy, Debug)]
pub struct Image<'a> {
    data: &'a [u32],
    width: i32,
    height: i32,
    stride: usize,
}

impl<'a> Image<'a> {
    /// Wraps pixel memory. Returns `None` when the slice is too short for the
    /// size, the stride is smaller than the width or a side is larger than
    /// [`crate::MAX_DIMENSION`].
    pub fn new(data: &'a [u32], width: i32, height: i32, stride: usize) -> Option<Image<'a>> {
        fits(data.len(), width, height, stride)
            .then_some(Image::trusted(data, width, height, stride))
    }

    pub(crate) fn trusted(data: &'a [u32], width: i32, height: i32, stride: usize) -> Image<'a> {
        Image {
            data,
            width,
            height,
            stride,
        }
    }

    /// Width in pixels.
    pub fn width(&self) -> i32 {
        self.width
    }

    /// Height in pixels.
    pub fn height(&self) -> i32 {
        self.height
    }

    /// The whole image as a rectangle at the origin.
    pub fn bounds(&self) -> Rect {
        Rect::from_size(self.width, self.height)
    }

    /// True when the image has no pixels.
    pub fn is_empty(&self) -> bool {
        self.width == 0 || self.height == 0
    }

    /// One line, or an empty slice when `y` is outside.
    pub fn row(&self, y: i32) -> &'a [u32] {
        if y < 0 || y >= self.height || self.width == 0 {
            return &[];
        }
        let start = y as usize * self.stride;
        &self.data[start..start + self.width as usize]
    }

    /// The pixel at `x`, `y`, or `None` outside the image.
    pub fn get(&self, x: i32, y: i32) -> Option<u32> {
        usize::try_from(x)
            .ok()
            .and_then(|x| self.row(y).get(x).copied())
    }

    /// The part of the image inside `area`, sharing the same memory.
    pub fn crop(&self, area: Rect) -> Image<'a> {
        let r = area.intersect(self.bounds());
        if r.is_empty() {
            return Image::trusted(&[], 0, 0, 0);
        }
        let start = r.y as usize * self.stride + r.x as usize;
        Image::trusted(&self.data[start..], r.w, r.h, self.stride)
    }

    /// A rotated copy.
    pub fn rotated(&self, rotation: Rotation) -> Surface<'static> {
        let (w, h) = rotation.size(self.width, self.height);
        let mut out = Surface::new(w, h);
        for y in 0..out.height() {
            self.rotated_row(rotation, 0, y, out.row_mut(y));
        }
        out
    }

    /// Fills `out` with line `y` of the rotated image, starting at column `x`.
    /// The caller keeps the span inside the rotated size.
    pub(crate) fn rotated_row(&self, rotation: Rotation, x: i32, y: i32, out: &mut [u32]) {
        let (w, h) = (self.width, self.height);
        match rotation {
            Rotation::R0 => {
                out.copy_from_slice(&self.row(y)[x as usize..x as usize + out.len()]);
            }
            Rotation::R180 => {
                let row = self.row(h - 1 - y);
                let end = (w - x) as usize;
                for (o, &p) in out.iter_mut().zip(row[..end].iter().rev()) {
                    *o = p;
                }
            }
            Rotation::R90 => {
                for (i, o) in out.iter_mut().enumerate() {
                    *o = self.data[(h - 1 - x - i as i32) as usize * self.stride + y as usize];
                }
            }
            Rotation::R270 => {
                let column = (w - 1 - y) as usize;
                for (i, o) in out.iter_mut().enumerate() {
                    *o = self.data[(x as usize + i) * self.stride + column];
                }
            }
        }
    }

    /// A resized copy. Shrinking averages all source pixels under each new one,
    /// growing interpolates between neighbours.
    pub fn scaled(&self, width: i32, height: i32) -> Surface<'static> {
        let mut out = Surface::new(width, height);
        if self.is_empty() || out.is_empty() {
            return out;
        }
        let (w, h) = (out.width(), out.height());
        let mut sampler = Resampler::new(self, w, h, 0..w);
        for y in 0..h {
            sampler.row(self, y, out.row_mut(y));
        }
        out
    }
}

/// A borrowed 8 bit coverage mask, for example a rendered glyph. 0 leaves the
/// destination alone and 255 paints it fully.
#[derive(Clone, Copy, Debug)]
pub struct Mask<'a> {
    data: &'a [u8],
    width: i32,
    height: i32,
    stride: usize,
}

impl<'a> Mask<'a> {
    /// Wraps coverage bytes. `stride` is the distance between lines in bytes.
    /// Returns `None` when the slice is too short.
    pub fn new(data: &'a [u8], width: i32, height: i32, stride: usize) -> Option<Mask<'a>> {
        fits(data.len(), width, height, stride).then_some(Mask {
            data,
            width,
            height,
            stride,
        })
    }

    /// Width in pixels.
    pub fn width(&self) -> i32 {
        self.width
    }

    /// Height in pixels.
    pub fn height(&self) -> i32 {
        self.height
    }

    /// One line, or an empty slice when `y` is outside.
    pub fn row(&self, y: i32) -> &'a [u8] {
        if y < 0 || y >= self.height || self.width == 0 {
            return &[];
        }
        let start = y as usize * self.stride;
        &self.data[start..start + self.width as usize]
    }
}
