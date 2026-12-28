//! Drawing layouts and terminal cells into anything that accepts masks.

use crate::cache::GlyphCache;
use crate::fontset::{CellMetrics, FontSet, GlyphSource, Weight};
use crate::gamma::Tone;
use crate::layout::Layout;

/// Where text is drawn. Implemented by the drawing library, so that this crate
/// does not depend on it.
pub trait MaskTarget {
    /// Blend `color` (0xAARRGGBB, premultiplied) through an 8 bit mask whose
    /// top left pixel goes to `(x, y)`. Rows of `coverage` are `stride` bytes
    /// apart and `coverage` holds at least `stride * (h - 1) + w` bytes. The
    /// rectangle may lie partly or wholly outside the target, which must clip.
    #[allow(clippy::too_many_arguments)]
    fn mask(&mut self, x: i32, y: i32, w: u32, h: u32, stride: usize, coverage: &[u8], color: u32);
}

impl<T: MaskTarget + ?Sized> MaskTarget for &mut T {
    fn mask(&mut self, x: i32, y: i32, w: u32, h: u32, stride: usize, coverage: &[u8], color: u32) {
        (**self).mask(x, y, w, h, stride, coverage, color);
    }
}

/// Widest underline that is drawn.
const MAX_FILL: u32 = 1 << 15;

/// Fill a rectangle through the mask interface.
fn fill(target: &mut (impl MaskTarget + ?Sized), x: i32, y: i32, w: u32, h: u32, color: u32) {
    const SOLID: [u8; 256] = [255; 256];
    let (w, h) = (w.min(MAX_FILL), h.min(MAX_FILL));
    for row in 0..h {
        let mut done = 0;
        while done < w {
            let part = (w - done).min(SOLID.len() as u32);
            target.mask(
                x.saturating_add(done as i32),
                y.saturating_add(row as i32),
                part,
                1,
                part as usize,
                &SOLID[..part as usize],
                color,
            );
            done += part;
        }
    }
}

impl Layout {
    /// Draw with the top left corner of the layout at `(x, y)`. The contrast
    /// correction follows the colour of each run.
    pub fn draw(
        &self,
        fonts: &FontSet,
        cache: &mut GlyphCache,
        x: f32,
        y: i32,
        target: &mut (impl MaskTarget + ?Sized),
    ) {
        self.draw_with(fonts, cache, x, y, None, target);
    }

    /// Like [`Layout::draw`] with a fixed contrast correction.
    pub fn draw_with(
        &self,
        fonts: &FontSet,
        cache: &mut GlyphCache,
        x: f32,
        y: i32,
        tone: Option<Tone>,
        target: &mut (impl MaskTarget + ?Sized),
    ) {
        for glyph in self.glyphs() {
            // Font glyphs go to the nearest quarter pixel, symbols to whole
            // pixels.
            let at = x + glyph.x;
            let quarters = match glyph.source {
                GlyphSource::Glyph { .. } => libm::floorf(at * 4.0 + 0.5) as i32,
                _ => (libm::floorf(at + 0.5) as i32).saturating_mul(4),
            };
            let tone = tone.unwrap_or_else(|| Tone::for_color(glyph.color));
            let image = cache.glyph(
                fonts,
                glyph.source,
                glyph.size,
                quarters.rem_euclid(4) as u8,
                tone,
            );
            if image.width == 0 || image.height == 0 {
                continue;
            }
            target.mask(
                quarters.div_euclid(4).saturating_add(image.left),
                y.saturating_add(glyph.y).saturating_add(image.top),
                image.width,
                image.height,
                image.width as usize,
                &image.coverage,
                glyph.color,
            );
        }
        let x = libm::floorf(x + 0.5) as i32;
        for d in self.decorations() {
            fill(
                target,
                x.saturating_add(d.x),
                y.saturating_add(d.y),
                d.width,
                d.height,
                d.color,
            );
        }
    }
}

/// How one terminal cell looks.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CellStyle {
    /// Stroke weight.
    pub weight: Weight,
    /// Font size in pixels, the one the [`CellMetrics`] were made for.
    pub size: f32,
    /// Text colour.
    pub color: u32,
    /// Columns the character takes, 1 or 2.
    pub span: u32,
}

impl GlyphCache {
    /// Draw a character into the cell whose top left corner is `(x, y)`.
    /// Combining marks are drawn by calling this again for the same cell. The
    /// caller paints the background, underline and strike through from the
    /// metrics.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_cell(
        &mut self,
        fonts: &FontSet,
        c: char,
        style: CellStyle,
        metrics: &CellMetrics,
        x: i32,
        y: i32,
        target: &mut (impl MaskTarget + ?Sized),
    ) {
        let image = self.cell(
            fonts,
            c,
            style.weight,
            style.size,
            metrics,
            style.span,
            Tone::for_color(style.color),
        );
        if image.width == 0 || image.height == 0 {
            return;
        }
        target.mask(
            x.saturating_add(image.left),
            y.saturating_add(image.top),
            image.width,
            image.height,
            image.width as usize,
            &image.coverage,
            style.color,
        );
    }
}
