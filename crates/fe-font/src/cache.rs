//! Rendered glyphs, kept until a byte limit pushes out the least recently
//! used ones.

use alloc::collections::BTreeMap;
use alloc::sync::Arc;
use alloc::vec::Vec;

use crate::fontset::{CellMetrics, Family, FontSet, GlyphSource, Weight, clamp_size};
use crate::gamma::{TextGamma, Tone};
use crate::hint::{self, VerticalMap};
use crate::outline::Outline;
use crate::raster::{GlyphImage, Rasterizer};
use crate::symbols;
use crate::unicode::is_invisible;

/// A good limit for a desktop program: several thousand small glyphs.
pub const DEFAULT_CACHE_BYTES: usize = 2 * 1024 * 1024;

/// Bytes charged for each entry besides its pixels, so that many empty images
/// cannot grow the cache without bound.
const ENTRY_COST: usize = 128;

/// Up to this size small side by side parts are snapped to columns.
const DOT_LIMIT: f32 = 24.0;

/// Marks the end of the recency list.
const NONE: usize = usize::MAX;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Key {
    source: GlyphSource,
    /// Size in 64ths of a pixel.
    size: u32,
    /// Quarter pixel offset, 0 to 3.
    subpixel: u8,
    tone: Tone,
    /// Zeros for text glyphs, the grid and span for terminal cells.
    cell: (u32, u32, u32),
}

#[derive(Debug)]
struct Entry {
    key: Key,
    image: Arc<GlyphImage>,
    newer: usize,
    older: usize,
}

/// Renders glyphs and remembers them. One cache serves one [`FontSet`], using
/// it with another one empties it.
#[derive(Debug)]
pub struct GlyphCache {
    map: BTreeMap<Key, usize>,
    entries: Vec<Entry>,
    free: Vec<usize>,
    newest: usize,
    oldest: usize,
    bytes: usize,
    limit: usize,
    font_set: u32,
    gamma: TextGamma,
    dark: [u8; 256],
    light: [u8; 256],
    rasterizer: Rasterizer,
    outline: Outline,
    misses: u64,
}

impl Default for GlyphCache {
    fn default() -> GlyphCache {
        GlyphCache::new(DEFAULT_CACHE_BYTES)
    }
}

impl GlyphCache {
    /// A cache holding at most `limit` bytes of images and bookkeeping.
    pub fn new(limit: usize) -> GlyphCache {
        let gamma = TextGamma::default();
        GlyphCache {
            map: BTreeMap::new(),
            entries: Vec::new(),
            free: Vec::new(),
            newest: NONE,
            oldest: NONE,
            bytes: 0,
            limit,
            font_set: 0,
            gamma,
            dark: gamma.dark_on_light.table(),
            light: gamma.light_on_dark.table(),
            rasterizer: Rasterizer::new(),
            outline: Outline::new(),
            misses: 0,
        }
    }

    /// Bytes currently charged against the limit.
    pub fn bytes(&self) -> usize {
        self.bytes
    }

    /// Number of images held.
    pub fn len(&self) -> usize {
        self.map.len()
    }

    /// Whether nothing is cached.
    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    /// How many images had to be drawn since the cache was made.
    pub fn misses(&self) -> u64 {
        self.misses
    }

    /// Forget all images.
    pub fn clear(&mut self) {
        self.map.clear();
        self.entries.clear();
        self.free.clear();
        (self.newest, self.oldest, self.bytes) = (NONE, NONE, 0);
    }

    /// The contrast curves in use.
    pub fn gamma(&self) -> TextGamma {
        self.gamma
    }

    /// Change the contrast curves. Cached images are dropped.
    pub fn set_gamma(&mut self, gamma: TextGamma) {
        self.gamma = gamma;
        self.dark = gamma.dark_on_light.table();
        self.light = gamma.light_on_dark.table();
        self.clear();
    }

    /// The image of a glyph whose origin sits `subpixel` quarters of a pixel
    /// right of a pixel column. `left` and `top` are relative to the origin on
    /// the baseline.
    pub fn glyph(
        &mut self,
        fonts: &FontSet,
        source: GlyphSource,
        size: f32,
        subpixel: u8,
        tone: Tone,
    ) -> Arc<GlyphImage> {
        let size = quantize(size);
        // Only font glyphs are positioned more finely than whole pixels.
        let subpixel = match source {
            GlyphSource::Glyph { .. } => subpixel % 4,
            _ => 0,
        };
        let key = Key {
            source,
            size,
            subpixel,
            tone,
            cell: (0, 0, 0),
        };
        self.fetch(fonts, key, |cache| cache.render(fonts, key))
    }

    /// The image of a character in a terminal cell that is `span` columns
    /// wide. `left` and `top` are relative to the top left corner of the cell.
    /// Line, block and symbol characters fill the cell exactly.
    #[allow(clippy::too_many_arguments)]
    pub fn cell(
        &mut self,
        fonts: &FontSet,
        c: char,
        weight: Weight,
        size: f32,
        metrics: &CellMetrics,
        span: u32,
        tone: Tone,
    ) -> Arc<GlyphImage> {
        // Spaces, joiners and variation selectors have nothing to show. They
        // must not turn into the box of a missing glyph.
        if c.is_whitespace() || is_invisible(c) {
            return Arc::default();
        }
        let span = span.clamp(1, 2);
        let width = metrics.width.clamp(1, 1024) * span;
        let height = metrics.height.clamp(1, 1024);
        let baseline = metrics.baseline.min(height);
        // Lines and blocks must tile, so they are never taken from a font.
        let source = if symbols::fills_cell(c) {
            GlyphSource::Symbol(c)
        } else {
            match fonts.resolve(c, Family::Mono, weight) {
                // A shape made for the grid is better than a proportional one.
                GlyphSource::Glyph { font, .. }
                    if symbols::is_symbol(c) && !fonts.is_family(font, Family::Mono) =>
                {
                    GlyphSource::Symbol(c)
                }
                source => source,
            }
        };
        let size = quantize(size);
        // Shades stand for exact proportions, correction would change them.
        let tone = if matches!(c, '\u{2591}'..='\u{2593}') {
            Tone::Linear
        } else {
            tone
        };
        let key = Key {
            source,
            size,
            subpixel: 0,
            tone,
            cell: (width, height, baseline),
        };
        self.fetch(fonts, key, |cache| {
            cache.render_cell(fonts, key, (width, height, baseline))
        })
    }

    fn fetch(
        &mut self,
        fonts: &FontSet,
        key: Key,
        draw: impl FnOnce(&mut GlyphCache) -> GlyphImage,
    ) -> Arc<GlyphImage> {
        if self.font_set != fonts.id() {
            self.clear();
            self.font_set = fonts.id();
        }
        if let Some(&slot) = self.map.get(&key) {
            self.unlink(slot);
            self.link_newest(slot);
            return self.entries[slot].image.clone();
        }
        self.misses += 1;
        let mut image = draw(self);
        match key.tone {
            Tone::Linear => {}
            Tone::DarkOnLight => adjust(&mut image, &self.dark),
            Tone::LightOnDark => adjust(&mut image, &self.light),
        }
        let image = Arc::new(image);
        self.insert(key, image.clone());
        image
    }

    fn insert(&mut self, key: Key, image: Arc<GlyphImage>) {
        let cost = image.coverage.len() + ENTRY_COST;
        if cost > self.limit {
            return;
        }
        while self.bytes + cost > self.limit && self.oldest != NONE {
            self.evict_oldest();
        }
        let entry = Entry {
            key,
            image,
            newer: NONE,
            older: NONE,
        };
        let slot = match self.free.pop() {
            Some(slot) => {
                self.entries[slot] = entry;
                slot
            }
            None => {
                self.entries.push(entry);
                self.entries.len() - 1
            }
        };
        self.link_newest(slot);
        self.map.insert(key, slot);
        self.bytes += cost;
    }

    fn evict_oldest(&mut self) {
        let slot = self.oldest;
        self.unlink(slot);
        let entry = &mut self.entries[slot];
        self.bytes -= entry.image.coverage.len() + ENTRY_COST;
        self.map.remove(&entry.key);
        entry.image = Arc::default();
        self.free.push(slot);
    }

    fn unlink(&mut self, slot: usize) {
        let (newer, older) = (self.entries[slot].newer, self.entries[slot].older);
        match newer {
            NONE => self.newest = older,
            n => self.entries[n].older = older,
        }
        match older {
            NONE => self.oldest = newer,
            o => self.entries[o].newer = newer,
        }
    }

    fn link_newest(&mut self, slot: usize) {
        self.entries[slot].newer = NONE;
        self.entries[slot].older = self.newest;
        match self.newest {
            NONE => self.oldest = slot,
            n => self.entries[n].newer = slot,
        }
        self.newest = slot;
    }

    fn render(&mut self, fonts: &FontSet, key: Key) -> GlyphImage {
        let size = key.size as f32 / 64.0;
        match key.source {
            GlyphSource::Glyph { font, glyph } => {
                if let Some(font) = fonts.font(font) {
                    let offset = f32::from(key.subpixel) / 4.0;
                    if let Some(image) = self.render_outline(font, glyph, size, offset, 1.0) {
                        return image;
                    }
                }
                symbol_box(fonts, GlyphSource::Missing, size)
            }
            source => symbol_box(fonts, source, size),
        }
    }

    /// Draw a font glyph. `None` when its data is damaged or too large.
    fn render_outline(
        &mut self,
        font: &crate::font::Font,
        glyph: u16,
        size: f32,
        offset: f32,
        squeeze: f32,
    ) -> Option<GlyphImage> {
        font.outline(glyph, &mut self.outline).ok()?;
        if self.outline.points().is_empty() {
            return Some(GlyphImage::default());
        }
        let scale = size / f32::from(font.metrics().units_per_em);
        // Horizontal scale, smaller than the vertical one for a glyph that has
        // to fit a narrower cell.
        let across = scale * squeeze;
        let mut vertical = VerticalMap::zones(&font.zones, size);
        vertical.snap_stems(&self.outline, &font.zones);
        vertical.separate_parts(&self.outline, &font.zones);
        if size <= DOT_LIMIT {
            hint::separate_dots(&mut self.outline, across, offset);
        }

        let place = |x: f32, y: f32| (x * across + offset, -vertical.map(y));
        let mut low = (f32::INFINITY, f32::INFINITY);
        let mut high = (f32::NEG_INFINITY, f32::NEG_INFINITY);
        for p in self.outline.points() {
            let (x, y) = place(p.x, p.y);
            low = (low.0.min(x), low.1.min(y));
            high = (high.0.max(x), high.1.max(y));
        }
        let (left, top) = (libm::floorf(low.0), libm::floorf(low.1));
        let width = libm::ceilf(high.0) - left;
        let height = libm::ceilf(high.1) - top;
        // Also rejects NaN.
        if !(width >= 0.0 && height >= 0.0)
            || !self.rasterizer.reset(width as usize, height as usize)
        {
            return None;
        }
        self.rasterizer.outline(&self.outline, |p| {
            let (x, y) = place(p.x, p.y);
            (x - left, y - top)
        });
        Some(GlyphImage {
            left: left as i32,
            top: top as i32,
            width: width as u32,
            height: height as u32,
            coverage: self.rasterizer.coverage(),
        })
    }

    fn render_cell(
        &mut self,
        fonts: &FontSet,
        key: Key,
        (width, height, baseline): (u32, u32, u32),
    ) -> GlyphImage {
        let size = key.size as f32 / 64.0;
        match key.source {
            GlyphSource::Glyph { font, glyph } => {
                if let Some(f) = fonts.font(font) {
                    // A proportional glyph wider than its columns is squeezed,
                    // or its ink would be cut off by the neighbours.
                    let natural = fonts.advance(key.source, size);
                    // Half a pixel of rounding in the column width is fine.
                    let squeeze = if natural > width as f32 + 0.5 {
                        width as f32 / natural
                    } else {
                        1.0
                    };
                    // Centre the glyph in its columns, to a quarter pixel.
                    let advance = natural * squeeze;
                    let origin = if advance == 0.0 {
                        // A combining mark expects to follow its base.
                        width as f32
                    } else {
                        libm::roundf((width as f32 - advance) * 2.0) / 4.0
                    };
                    let whole = libm::floorf(origin);
                    let offset = origin - whole;
                    if let Some(mut image) = self.render_outline(f, glyph, size, offset, squeeze) {
                        // A damaged font can put ink absurdly far away.
                        image.left = image.left.saturating_add(whole as i32);
                        image.top = image.top.saturating_add(baseline as i32);
                        return image;
                    }
                }
                symbols::cell_image(None, width, height, baseline)
            }
            GlyphSource::Symbol(c) => symbols::cell_image(Some(c), width, height, baseline),
            GlyphSource::Missing => symbols::cell_image(None, width, height, baseline),
        }
    }
}

/// A symbol or the missing box used inside proportional text, placed on the
/// baseline.
fn symbol_box(fonts: &FontSet, source: GlyphSource, size: f32) -> GlyphImage {
    let line = fonts.line_metrics(Family::Mono, Weight::REGULAR, size);
    let width = fonts.advance(source, size) as u32;
    let height = (line.ascent + line.descent).max(1) as u32;
    let baseline = line.ascent.max(0) as u32;
    let c = match source {
        GlyphSource::Symbol(c) => Some(c),
        _ => None,
    };
    let mut image = symbols::cell_image(c, width, height, baseline);
    image.top -= baseline as i32;
    image
}

fn adjust(image: &mut GlyphImage, table: &[u8; 256]) {
    for v in &mut image.coverage {
        *v = table[usize::from(*v)];
    }
}

fn quantize(size: f32) -> u32 {
    libm::roundf(clamp_size(size) * 64.0) as u32
}
