//! Rounded rectangles on whole pixels, the shape of nearly every control.
//!
//! Only the four corner squares need anti-aliasing and they are mirror images
//! of each other, so one small tile per radius is rasterized and the rest is
//! plain runs.

use crate::geom::{Point, Rect};
use crate::paint::{Painter, Sink};
use crate::path::{Path, Polylines};
use crate::raster::{FillRule, Rasterizer};
use alloc::vec::Vec;

/// Larger corners go through the general path filler.
const MAX_SIZE: i32 = 64;
const MAX_TILES: usize = 16;

/// The top left corner of a shape and its mirror image, `size` pixels square.
struct Tile {
    radius: u32,
    size: i32,
    left: Vec<u8>,
    right: Vec<u8>,
}

/// Corner tiles that have been made so far.
#[derive(Default)]
pub(crate) struct Corners {
    tiles: Vec<Tile>,
}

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

fn render(radius: f32) -> Tile {
    let size = libm::ceilf(radius) as i32;
    let n = size as usize;
    let mut left = alloc::vec![0u8; n * n];
    if size > 0 {
        let far = size as f32;
        // The same curve as Path::round_rect draws.
        let k = radius * (1.0 - 0.552_284_8);
        let mut path = Path::new();
        path.move_to(far, 0.0);
        path.line_to(radius, 0.0);
        path.cubic_to(k, 0.0, 0.0, k, 0.0, radius);
        path.line_to(0.0, far);
        path.line_to(far, far);
        path.close();
        let mut lines = Polylines::default();
        path.flatten(|p: Point| p, 0.05, &mut lines);
        let mut raster = Rasterizer::default();
        raster.reset();
        for part in &lines.parts {
            raster.polygon(&lines.points[part.start..part.end]);
        }
        let mut sink = Bytes {
            data: &mut left,
            width: n,
        };
        raster.fill(Rect::from_size(size, size), FillRule::NonZero, &mut sink);
    }
    let mut right = left.clone();
    if n > 0 {
        for row in right.chunks_exact_mut(n) {
            row.reverse();
        }
    }
    Tile {
        radius: radius.to_bits(),
        size,
        left,
        right,
    }
}

impl Corners {
    fn tile(&mut self, radius: f32) -> usize {
        let bits = radius.to_bits();
        if let Some(i) = self.tiles.iter().position(|t| t.radius == bits) {
            return i;
        }
        self.tiles.push(render(radius));
        self.tiles.len() - 1
    }

    /// Paints a rounded rectangle on whole pixels, or only its border of
    /// `border` pixels when that is not zero. Radii are listed clockwise from
    /// the top left. Returns false, having painted nothing, when the shape
    /// does not suit this method.
    pub fn draw(
        &mut self,
        painter: &mut Painter<'_, '_>,
        clip: Rect,
        rect: Rect,
        radii: [f32; 4],
        border: i32,
    ) -> bool {
        let sizes = radii.map(|r| libm::ceilf(r.clamp(0.0, 1.0e6)) as i32);
        if sizes.iter().any(|&s| s > MAX_SIZE) || border < 0 {
            return false;
        }
        // Each side must have room for both of its corners and border strips.
        let [a, b, c, d] = sizes.map(|s| i64::from(s.max(border)));
        let (w, h) = (i64::from(rect.w), i64::from(rect.h));
        if a + b > w || d + c > w || a + d > h || b + c > h {
            return false;
        }
        let area = rect.intersect(clip);
        if area.is_empty() {
            return true;
        }
        if self.tiles.len() + 8 > MAX_TILES {
            self.tiles.clear();
        }
        let outer = radii.map(|r| self.tile(r));
        let inner = radii.map(|r| {
            if border > 0 {
                self.tile((r - border as f32).max(0.0))
            } else {
                0
            }
        });
        let mut ring = [0u8; MAX_SIZE as usize];
        // Corner order: top left, top right, bottom right, bottom left.
        const RIGHT: [bool; 4] = [false, true, true, false];
        let (x0, x1) = (rect.x, rect.right());
        for y in area.y..area.bottom() {
            let from_top = y - rect.y;
            let from_bottom = rect.bottom() - 1 - y;
            let edge = border == 0 || from_top < border || from_bottom < border;
            let pick = |top: usize, bottom: usize| {
                if from_top < sizes[top] {
                    Some((top, from_top))
                } else if from_bottom < sizes[bottom] {
                    Some((bottom, from_bottom))
                } else {
                    None
                }
            };
            // The columns left and right of the middle part of this line.
            let mut middle = (x0, x1);
            for (side, corner) in [pick(0, 3), pick(1, 2)].into_iter().enumerate() {
                let Some((corner, line)) = corner else {
                    if !edge {
                        let start = if side == 0 { x0 } else { x1 - border };
                        run(painter, area, y, start, start + border);
                    }
                    continue;
                };
                let tile = &self.tiles[outer[corner]];
                let n = tile.size as usize;
                let start = line as usize * n;
                let pixels = if RIGHT[corner] {
                    &tile.right
                } else {
                    &tile.left
                };
                let mut row = &pixels[start..start + n];
                if border > 0 && line >= border {
                    ring[..n].copy_from_slice(row);
                    let hole = &self.tiles[inner[corner]];
                    // Columns of this square that reach into the hole.
                    for i in border as usize..n {
                        let (i, column) = (i - border as usize, i);
                        let j = (line - border) as usize;
                        let m = hole.size as usize;
                        let cover = if i < m && j < m {
                            hole.left[j * m + i]
                        } else {
                            255
                        };
                        // `column` counts from the outer edge inwards.
                        let at = if RIGHT[corner] {
                            n - 1 - column
                        } else {
                            column
                        };
                        ring[at] = ring[at].saturating_sub(cover);
                    }
                    row = &ring[..n];
                }
                let left = if side == 0 { x0 } else { x1 - tile.size };
                if side == 0 {
                    middle.0 = left + tile.size;
                } else {
                    middle.1 = left;
                }
                let from = left.max(area.x);
                let to = (left + tile.size).min(area.right());
                if from < to {
                    painter.mask(y, from, &row[(from - left) as usize..(to - left) as usize]);
                }
            }
            if edge {
                run(painter, area, y, middle.0, middle.1);
            }
        }
        true
    }
}

/// A fully covered run, cut to the area.
fn run(painter: &mut Painter<'_, '_>, area: Rect, y: i32, x0: i32, x1: i32) {
    painter.run(y, x0.max(area.x), x1.min(area.right()), 255);
}
