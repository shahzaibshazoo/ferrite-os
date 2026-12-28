//! Soft shadows of rounded rectangles.
//!
//! A blurred corner looks the same whatever the size of the box, so only a
//! small tile with the four corners is blurred and kept. The straight edges are
//! stretched from its middle row and column.

use crate::color::Color;
use crate::geom::{Point, Rect, RectF, round};
use crate::paint::{Painter, Sink, Transform, snap};
use crate::path::{Path, Polylines, Radii};
use crate::raster::{FillRule, Rasterizer};
use alloc::vec::Vec;

/// Largest blur in surface pixels.
const MAX_BLUR: i32 = 128;
/// Largest corner radius of a shadow in surface pixels.
const MAX_RADIUS: f32 = 256.0;
/// Tiles are dropped, oldest first, beyond these limits.
const MAX_BYTES: usize = 4 << 20;
const MAX_ENTRIES: usize = 32;

/// A shadow in logical units, like the CSS `box-shadow` property.
///
/// The shadow is the box, moved by `dx`, `dy`, grown by `spread` on every side
/// and with its edge softened over `blur` units to each side. Nothing is
/// painted where the box itself is certain to cover it (everything but the
/// corner squares), so draw the box on top afterwards.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shadow {
    /// Colour and opacity at the darkest point.
    pub color: Color,
    /// Offset to the right.
    pub dx: f32,
    /// Offset downwards.
    pub dy: f32,
    /// Distance over which the edge fades, to the inside and to the outside.
    pub blur: f32,
    /// Growth of the box before blurring. May be negative.
    pub spread: f32,
}

impl Shadow {
    /// A shadow from all its values.
    pub const fn new(color: Color, dx: f32, dy: f32, blur: f32, spread: f32) -> Shadow {
        Shadow {
            color,
            dx,
            dy,
            blur,
            spread,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Key {
    width: i32,
    height: i32,
    radii: [u32; 4],
    blur: i32,
}

struct Tile {
    key: Key,
    width: i32,
    coverage: Vec<u8>,
}

/// Blurred tiles that are kept between frames. A compositor or toolkit holds
/// one and passes it to [`crate::Canvas::shadow`].
#[derive(Default)]
pub struct ShadowCache {
    /// Least recently used first.
    tiles: Vec<Tile>,
}

impl core::fmt::Debug for ShadowCache {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("ShadowCache")
            .field("tiles", &self.len())
            .field("bytes", &self.bytes())
            .finish()
    }
}

impl ShadowCache {
    /// An empty cache.
    pub const fn new() -> ShadowCache {
        ShadowCache { tiles: Vec::new() }
    }

    /// Number of tiles held.
    pub fn len(&self) -> usize {
        self.tiles.len()
    }

    /// True when no tile is held.
    pub fn is_empty(&self) -> bool {
        self.tiles.is_empty()
    }

    /// Memory used by the tiles.
    pub fn bytes(&self) -> usize {
        self.tiles.iter().map(|t| t.coverage.len()).sum()
    }

    /// Frees all tiles.
    pub fn clear(&mut self) {
        self.tiles.clear();
    }

    fn tile(&mut self, key: Key, radii: Radii) -> &Tile {
        if let Some(i) = self.tiles.iter().position(|t| t.key == key) {
            let t = self.tiles.remove(i);
            self.tiles.push(t);
        } else {
            let tile = render(key, radii);
            while !self.tiles.is_empty()
                && (self.tiles.len() >= MAX_ENTRIES
                    || self.bytes() + tile.coverage.len() > MAX_BYTES)
            {
                self.tiles.remove(0);
            }
            self.tiles.push(tile);
        }
        // The wanted tile is now the last one, the list cannot be empty.
        &self.tiles[self.tiles.len() - 1]
    }
}

/// Writes shape coverage into a byte buffer.
struct Bytes<'a> {
    data: &'a mut [u8],
    width: usize,
}

impl Sink for Bytes<'_> {
    fn run(&mut self, y: i32, x0: i32, x1: i32, coverage: u8) {
        let row = y as usize * self.width;
        self.data[row + x0 as usize..row + x1 as usize].fill(coverage);
    }

    fn mask(&mut self, y: i32, x0: i32, coverage: &[u8]) {
        let start = y as usize * self.width + x0 as usize;
        self.data[start..start + coverage.len()].copy_from_slice(coverage);
    }
}

/// The coverage of a blurred rounded rectangle of `key.width` x `key.height`
/// with `key.blur` pixels of room on every side.
fn render(key: Key, radii: Radii) -> Tile {
    let width = key.width + 2 * key.blur;
    let height = key.height + 2 * key.blur;
    let (w, h) = (width as usize, height as usize);
    let mut coverage = alloc::vec![0u8; w * h];

    let mut path = Path::new();
    path.round_rect(
        RectF::new(
            key.blur as f32,
            key.blur as f32,
            key.width as f32,
            key.height as f32,
        ),
        radii,
    );
    let mut lines = Polylines::default();
    path.flatten(|p: Point| p, 0.05, &mut lines);
    let mut raster = Rasterizer::default();
    raster.reset();
    for part in &lines.parts {
        raster.polygon(&lines.points[part.start..part.end]);
    }
    let mut sink = Bytes {
        data: &mut coverage,
        width: w,
    };
    raster.fill(Rect::from_size(width, height), FillRule::NonZero, &mut sink);

    if key.blur > 0 {
        // Three box blurs whose radii add up to the blur come close to a
        // Gaussian and reach exactly that far.
        let mut a: Vec<u16> = coverage.iter().map(|&c| u16::from(c) << 8).collect();
        let mut b = alloc::vec![0u16; a.len()];
        for pass in 0..3 {
            let radius = ((key.blur + pass) / 3) as usize;
            blur_lines(&a, &mut b, w, radius);
            blur_columns(&b, &mut a, w, radius);
        }
        for (c, &v) in coverage.iter_mut().zip(&a) {
            *c = ((u32::from(v) + 128) >> 8).min(255) as u8;
        }
    }
    Tile {
        key,
        width,
        coverage,
    }
}

fn divider(radius: usize) -> impl Fn(u32) -> u16 {
    let size = 2 * radius as u64 + 1;
    let reciprocal = ((1u64 << 24) + size / 2) / size;
    move |sum| ((u64::from(sum) * reciprocal + (1 << 23)) >> 24).min(65535) as u16
}

/// Box blur along the lines, with nothing outside them.
fn blur_lines(from: &[u16], to: &mut [u16], width: usize, radius: usize) {
    let average = divider(radius);
    for (src, dst) in from.chunks_exact(width).zip(to.chunks_exact_mut(width)) {
        let mut sum: u32 = src.iter().take(radius + 1).map(|&v| u32::from(v)).sum();
        for (x, out) in dst.iter_mut().enumerate() {
            *out = average(sum);
            if let Some(&v) = src.get(x + radius + 1) {
                sum += u32::from(v);
            }
            if x >= radius {
                sum -= u32::from(src[x - radius]);
            }
        }
    }
}

/// Box blur down the columns, with nothing outside them.
fn blur_columns(from: &[u16], to: &mut [u16], width: usize, radius: usize) {
    let average = divider(radius);
    let mut sums = alloc::vec![0u32; width];
    for row in from.chunks_exact(width).take(radius + 1) {
        for (s, &v) in sums.iter_mut().zip(row) {
            *s += u32::from(v);
        }
    }
    let height = from.len() / width;
    for (y, dst) in to.chunks_exact_mut(width).enumerate() {
        for (out, &s) in dst.iter_mut().zip(&sums) {
            *out = average(s);
        }
        if y + radius + 1 < height {
            let row = &from[(y + radius + 1) * width..(y + radius + 2) * width];
            for (s, &v) in sums.iter_mut().zip(row) {
                *s += u32::from(v);
            }
        }
        if y >= radius {
            let row = &from[(y - radius) * width..(y - radius + 1) * width];
            for (s, &v) in sums.iter_mut().zip(row) {
                *s -= u32::from(v);
            }
        }
    }
}

/// How one axis of a tile maps onto the shadow.
#[derive(Clone, Copy)]
struct Axis {
    /// Length of the shadow.
    outer: i32,
    /// Length of the tile.
    tile: i32,
}

impl Axis {
    /// The tile position for a shadow position.
    fn map(self, i: i32) -> i32 {
        if self.outer == self.tile || i < self.tile / 2 {
            i
        } else if i >= self.outer - self.tile / 2 {
            self.tile - (self.outer - i)
        } else {
            self.tile / 2
        }
    }
}

/// Paints the part `from..to` of one shadow line.
fn line(
    painter: &mut Painter<'_, '_>,
    y: i32,
    from: i32,
    to: i32,
    left: i32,
    axis: Axis,
    row: &[u8],
) {
    if to <= from {
        return;
    }
    if axis.outer == axis.tile {
        painter.mask(y, from, &row[(from - left) as usize..(to - left) as usize]);
        return;
    }
    let half = axis.tile / 2;
    let middle = (left + half, left + axis.outer - half);
    // The first corner.
    let end = to.min(middle.0);
    if from < end {
        painter.mask(y, from, &row[(from - left) as usize..(end - left) as usize]);
    }
    // The stretched middle.
    painter.run(y, from.max(middle.0), to.min(middle.1), row[half as usize]);
    // The second corner.
    let start = from.max(middle.1);
    if start < to {
        let shift = axis.tile - axis.outer - left;
        painter.mask(
            y,
            start,
            &row[(start + shift) as usize..(to + shift) as usize],
        );
    }
}

pub(crate) fn draw(
    painter: &mut Painter<'_, '_>,
    clip: Rect,
    transform: Transform,
    rect: RectF,
    radii: Radii,
    shadow: &Shadow,
    cache: &mut ShadowCache,
) {
    let scale = transform.scale;
    let pixels = |v: f32| round((v * scale).clamp(-4096.0, 4096.0));
    // Shadows sit on whole pixels, their edges are soft anyway.
    let box_rect = snap(transform.rect(rect)).round();
    if box_rect.is_empty() || shadow.color.a == 0 {
        return;
    }
    let blur = pixels(shadow.blur).clamp(0, MAX_BLUR);
    let spread = pixels(shadow.spread);
    let shape = box_rect
        .offset(pixels(shadow.dx), pixels(shadow.dy))
        .inset(-spread);
    if shape.is_empty() {
        return;
    }
    let outer = shape.inset(-blur);
    let area = outer.intersect(clip);
    if area.is_empty() {
        return;
    }
    // The corners of the box as it will be drawn. `fitted` turns NaN into 0.
    let real_radii = radii
        .map(|v| v * scale)
        .fitted(box_rect.w as f32, box_rect.h as f32);
    // The shadow's own corners are limited to keep its tile small.
    let box_radii = real_radii.map(|r| r.min(MAX_RADIUS));
    let shape_radii = box_radii
        .map(|r| {
            if r > 0.0 {
                (r + spread as f32).clamp(0.0, MAX_RADIUS)
            } else {
                0.0
            }
        })
        .fitted(shape.w as f32, shape.h as f32);
    // A shape at least this long has a straight middle that can be stretched.
    let stretch = 2 * (libm::ceilf(shape_radii.largest()) as i32 + blur) + 1;
    // Smaller shapes are blurred whole, which is cheap because they are small.
    let width = shape.w.min(stretch);
    let height = shape.h.min(stretch);
    let key = Key {
        width,
        height,
        radii: [
            shape_radii.top_left.to_bits(),
            shape_radii.top_right.to_bits(),
            shape_radii.bottom_right.to_bits(),
            shape_radii.bottom_left.to_bits(),
        ],
        blur,
    };
    let tile = cache.tile(key, shape_radii);
    let columns = Axis {
        outer: outer.w,
        tile: width + 2 * blur,
    };
    let rows = Axis {
        outer: outer.h,
        tile: height + 2 * blur,
    };

    // A box drawn without snapping only covers its edge pixels in part, so the
    // hidden area is limited to pixels that lie fully inside it either way.
    let exact = transform.rect(rect);
    let covered = Rect::from_edges(
        box_rect.x.max(libm::ceilf(exact.x) as i32),
        box_rect.y.max(libm::ceilf(exact.y) as i32),
        box_rect.right().min(libm::floorf(exact.right()) as i32),
        box_rect.bottom().min(libm::floorf(exact.bottom()) as i32),
    );

    // Lines and columns the box covers for certain.
    let inner = |a: f32, b: f32| libm::ceilf(a.max(b)) as i32;
    let top = inner(real_radii.top_left, real_radii.top_right);
    let bottom = inner(real_radii.bottom_left, real_radii.bottom_right);
    let left = inner(real_radii.top_left, real_radii.bottom_left);
    let right = inner(real_radii.top_right, real_radii.bottom_right);

    for y in area.y..area.bottom() {
        let start = rows.map(y - outer.y) as usize * tile.width as usize;
        let row = &tile.coverage[start..start + tile.width as usize];
        let hidden = if y < covered.y || y >= covered.bottom() {
            (0, 0)
        } else if y >= covered.y + top && y < covered.bottom() - bottom {
            (covered.x, covered.right())
        } else {
            (covered.x + left, covered.right() - right)
        };
        let (from, to) = (area.x, area.right());
        if hidden.1 > hidden.0 {
            line(painter, y, from, to.min(hidden.0), outer.x, columns, row);
            line(painter, y, from.max(hidden.1), to, outer.x, columns, row);
        } else {
            line(painter, y, from, to, outer.x, columns, row);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Color, Surface};

    #[test]
    fn stretched_tiles_match_blurring_the_whole_shape() {
        for (w, h, radius, blur) in [(120, 90, 10.0, 24), (61, 200, 0.0, 9), (75, 75, 18.0, 1)] {
            let shadow = Shadow::new(Color::BLACK, 0.0, 0.0, blur as f32, 0.0);
            let mut cache = ShadowCache::new();
            let mut s = Surface::new(w + 2 * blur, h + 2 * blur);
            s.canvas()
                .shadow(Rect::new(blur, blur, w, h), radius, &shadow, &mut cache);
            assert!(cache.tiles[0].width < w + 2 * blur, "not stretched");
            let whole = render(
                Key {
                    width: w,
                    height: h,
                    radii: [0; 4],
                    blur,
                },
                Radii::all(radius),
            );
            let inside = Rect::new(blur, blur, w, h).inset(radius as i32);
            for y in 0..s.height() {
                for x in 0..s.width() {
                    let expected = if inside.contains(x, y) {
                        // Hidden under the box, not painted.
                        continue;
                    } else if Rect::new(blur, blur, w, h).contains(x, y) {
                        // The strips beside the corners are hidden as well.
                        let dx = x >= inside.x && x < inside.right();
                        let dy = y >= inside.y && y < inside.bottom();
                        if dx || dy {
                            continue;
                        }
                        whole.coverage[(y * whole.width + x) as usize]
                    } else {
                        whole.coverage[(y * whole.width + x) as usize]
                    };
                    assert_eq!(s.row(y)[x as usize] >> 24, u32::from(expected), "{x},{y}");
                }
            }
        }
    }

    #[test]
    fn the_cache_stays_small() {
        let mut cache = ShadowCache::new();
        let mut s = Surface::new(8, 8);
        for blur in 0..100 {
            let shadow = Shadow::new(Color::BLACK, 0.0, 0.0, blur as f32, 0.0);
            s.canvas()
                .shadow(Rect::new(0, 0, 900, 900), 200.0, &shadow, &mut cache);
            assert!(cache.len() <= MAX_ENTRIES);
            assert!(cache.len() == 1 || cache.bytes() <= MAX_BYTES);
        }
    }
}
