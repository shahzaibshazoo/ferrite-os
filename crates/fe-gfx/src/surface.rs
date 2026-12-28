//! Writable pixel memory.

use crate::canvas::Canvas;
use crate::color::Color;
use crate::geom::Rect;
use crate::image::Image;
use alloc::vec::Vec;

/// The largest width or height of a surface or image.
pub const MAX_DIMENSION: i32 = 16384;

/// True when a slice of `len` pixels can hold an image of this shape.
pub(crate) fn fits(len: usize, width: i32, height: i32, stride: usize) -> bool {
    if !(0..=MAX_DIMENSION).contains(&width) || !(0..=MAX_DIMENSION).contains(&height) {
        return false;
    }
    if width == 0 || height == 0 {
        return true;
    }
    stride >= width as usize
        && (height as usize - 1)
            .checked_mul(stride)
            .and_then(|n| n.checked_add(width as usize))
            .is_some_and(|need| need <= len)
}

enum Buffer<'a> {
    Owned(Vec<u32>),
    Borrowed(&'a mut [u32]),
}

/// A rectangle of premultiplied `0xAARRGGBB` pixels, either owned or borrowed
/// from the caller (a mapped frame buffer or shared memory).
///
/// `stride` is the distance between two lines in pixels, not in bytes.
pub struct Surface<'a> {
    buffer: Buffer<'a>,
    width: i32,
    height: i32,
    stride: usize,
}

impl core::fmt::Debug for Surface<'_> {
    /// Size and stride, not the pixels.
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Surface")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("stride", &self.stride)
            .finish_non_exhaustive()
    }
}

impl Surface<'static> {
    /// A new transparent surface. When the size is not between 0 and
    /// [`MAX_DIMENSION`], or there is not enough memory, the result is an empty
    /// surface of size 0 x 0. Use [`Surface::try_new`] to tell these apart.
    pub fn new(width: i32, height: i32) -> Surface<'static> {
        Surface::try_new(width, height).unwrap_or(Surface {
            buffer: Buffer::Owned(Vec::new()),
            width: 0,
            height: 0,
            stride: 0,
        })
    }

    /// A new transparent surface, or `None` when the size is out of range or
    /// memory is short.
    pub fn try_new(width: i32, height: i32) -> Option<Surface<'static>> {
        if !(0..=MAX_DIMENSION).contains(&width) || !(0..=MAX_DIMENSION).contains(&height) {
            return None;
        }
        let len = width as usize * height as usize;
        let mut pixels = Vec::new();
        pixels.try_reserve_exact(len).ok()?;
        pixels.resize(len, 0);
        Some(Surface {
            buffer: Buffer::Owned(pixels),
            width,
            height,
            stride: width as usize,
        })
    }

    /// Takes over a vector of exactly `width * height` pixels.
    pub fn from_vec(pixels: Vec<u32>, width: i32, height: i32) -> Option<Surface<'static>> {
        let stride = usize::try_from(width).ok()?;
        if !fits(pixels.len(), width, height, stride) {
            return None;
        }
        (pixels.len() == stride * usize::try_from(height).ok()?).then_some(Surface {
            buffer: Buffer::Owned(pixels),
            width,
            height,
            stride,
        })
    }
}

impl<'a> Surface<'a> {
    /// Draws into memory owned by the caller. Returns `None` when the slice is
    /// too short for the size or the stride is smaller than the width.
    pub fn borrowed(
        pixels: &'a mut [u32],
        width: i32,
        height: i32,
        stride: usize,
    ) -> Option<Surface<'a>> {
        fits(pixels.len(), width, height, stride).then_some(Surface {
            buffer: Buffer::Borrowed(pixels),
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

    /// Pixels from the start of one line to the start of the next.
    pub fn stride(&self) -> usize {
        self.stride
    }

    /// The whole surface as a rectangle at the origin.
    pub fn bounds(&self) -> Rect {
        Rect::from_size(self.width, self.height)
    }

    /// True when the surface has no pixels.
    pub fn is_empty(&self) -> bool {
        self.width == 0 || self.height == 0
    }

    /// The underlying memory, including the space between lines.
    pub fn pixels(&self) -> &[u32] {
        match &self.buffer {
            Buffer::Owned(v) => v,
            Buffer::Borrowed(s) => s,
        }
    }

    /// The underlying memory, writable.
    pub fn pixels_mut(&mut self) -> &mut [u32] {
        match &mut self.buffer {
            Buffer::Owned(v) => v,
            Buffer::Borrowed(s) => s,
        }
    }

    /// One line, or an empty slice when `y` is outside.
    pub fn row(&self, y: i32) -> &[u32] {
        self.image().row(y)
    }

    /// One line, writable, or an empty slice when `y` is outside.
    pub fn row_mut(&mut self, y: i32) -> &mut [u32] {
        // Without a width there is no memory behind a line, whatever the stride.
        if y < 0 || y >= self.height || self.width == 0 {
            return &mut [];
        }
        let (start, width) = (y as usize * self.stride, self.width as usize);
        &mut self.pixels_mut()[start..start + width]
    }

    /// The pixel at `x`, `y`, or `None` outside the surface.
    pub fn get(&self, x: i32, y: i32) -> Option<u32> {
        self.image().get(x, y)
    }

    /// Stores a premultiplied pixel. Positions outside are ignored.
    pub fn set(&mut self, x: i32, y: i32, pixel: u32) {
        if let Some(p) = usize::try_from(x)
            .ok()
            .and_then(|x| self.row_mut(y).get_mut(x))
        {
            *p = pixel;
        }
    }

    /// The surface as a source for blits.
    pub fn image(&self) -> Image<'_> {
        Image::trusted(self.pixels(), self.width, self.height, self.stride)
    }

    /// A canvas that draws on this surface.
    pub fn canvas(&mut self) -> Canvas<'_> {
        let (width, height, stride) = (self.width, self.height, self.stride);
        Canvas::from_parts(self.pixels_mut(), width, height, stride)
    }

    /// Sets every pixel to a colour.
    pub fn clear(&mut self, color: Color) {
        self.fill_rect(self.bounds(), color);
    }

    /// Replaces the pixels of a rectangle with a colour. Nothing is blended.
    pub fn fill_rect(&mut self, rect: Rect, color: Color) {
        let r = rect.intersect(self.bounds());
        let p = color.premultiplied();
        for y in r.y..r.bottom() {
            self.row_mut(y)[r.x as usize..r.right() as usize].fill(p);
        }
    }

    /// Copies `area` of `source` so that its corner lands on `x`, `y`. Parts
    /// outside either image are left out. Nothing is blended. This is what a
    /// compositor uses to take over the changed part of a window.
    pub fn copy_from(&mut self, source: &Image<'_>, area: Rect, x: i32, y: i32) {
        let src = area.intersect(source.bounds());
        // Where the clipped source lands, in wide integers so it cannot wrap.
        let x = i64::from(x) + i64::from(src.x) - i64::from(area.x);
        let y = i64::from(y) + i64::from(src.y) - i64::from(area.y);
        let x0 = x.max(0);
        let y0 = y.max(0);
        let x1 = (x + i64::from(src.w)).min(i64::from(self.width));
        let y1 = (y + i64::from(src.h)).min(i64::from(self.height));
        if src.is_empty() || x1 <= x0 || y1 <= y0 {
            return;
        }
        let sx = (i64::from(src.x) + x0 - x) as usize;
        let n = (x1 - x0) as usize;
        for line in y0..y1 {
            let sy = (i64::from(src.y) + line - y) as i32;
            let from = &source.row(sy)[sx..sx + n];
            self.row_mut(line as i32)[x0 as usize..x1 as usize].copy_from_slice(from);
        }
    }

    /// Moves the contents of `area` by `dx`, `dy` inside that rectangle, as when
    /// a terminal or list scrolls. The strip that is uncovered keeps its old
    /// pixels, the caller draws it anew.
    pub fn scroll(&mut self, area: Rect, dx: i32, dy: i32) {
        let area = area.intersect(self.bounds());
        let target = area.offset(dx, dy).intersect(area);
        if target.is_empty() || (dx == 0 && dy == 0) {
            return;
        }
        let stride = self.stride;
        let n = target.w as usize;
        let data = self.pixels_mut();
        for i in 0..target.h {
            // Start at the far end so that no source line is overwritten early.
            let y = if dy > 0 {
                target.bottom() - 1 - i
            } else {
                target.y + i
            };
            let from = (y - dy) as usize * stride + (target.x - dx) as usize;
            let to = y as usize * stride + target.x as usize;
            data.copy_within(from..from + n, to);
        }
    }

    /// Blurs the colours inside `area` and makes it opaque. See
    /// [`crate::blur::box_blur_opaque`].
    pub fn blur(&mut self, area: Rect, radius: u32, passes: u32) {
        crate::blur::box_blur_opaque(self, area, radius, passes);
    }
}
