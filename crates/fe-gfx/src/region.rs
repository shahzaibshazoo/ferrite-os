//! The list of areas that have to be redrawn.

use crate::geom::Rect;
use alloc::vec::Vec;

/// A small set of rectangles that do not overlap.
///
/// Every pixel that was added is covered. The set may cover a little more,
/// because rectangles are joined when that wastes little area, when they
/// overlap or when the list would grow past [`Region::MAX_RECTS`]. Because the
/// rectangles never overlap, a caller can redraw each one in turn and no pixel
/// is blended twice.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Region {
    rects: Vec<Rect>,
}

/// Joining is preferred to a second redraw pass when it adds no more than this.
const CHEAP_PIXELS: i64 = 1024;

/// Pixels the union covers that neither rectangle does.
fn waste(a: Rect, b: Rect) -> i64 {
    a.union(b).area() - a.area() - b.area() + a.intersect(b).area()
}

impl Region {
    /// The largest number of rectangles a region keeps.
    pub const MAX_RECTS: usize = 16;

    /// An empty region.
    pub const fn new() -> Region {
        Region { rects: Vec::new() }
    }

    /// Adds an area. Empty rectangles are ignored.
    pub fn add(&mut self, rect: Rect) {
        if rect.is_empty() {
            return;
        }
        self.absorb(rect);
        while self.rects.len() > Self::MAX_RECTS {
            let mut best = (0, 1, i64::MAX);
            for (i, &a) in self.rects.iter().enumerate() {
                for (j, &b) in self.rects.iter().enumerate().skip(i + 1) {
                    let w = waste(a, b);
                    if w < best.2 {
                        best = (i, j, w);
                    }
                }
            }
            // The higher index first, so the lower one stays valid.
            let b = self.rects.swap_remove(best.1);
            let a = self.rects.swap_remove(best.0);
            self.absorb(a.union(b));
        }
    }

    /// Inserts `rect` after joining it with everything it overlaps or nearly
    /// touches. Each join removes one entry, so this ends.
    fn absorb(&mut self, mut rect: Rect) {
        let mut i = 0;
        while i < self.rects.len() {
            let other = self.rects[i];
            if other.contains_rect(rect) {
                return;
            }
            let slack = CHEAP_PIXELS.min((other.area() + rect.area()) / 4);
            if other.intersects(rect) || waste(other, rect) <= slack {
                self.rects.swap_remove(i);
                rect = rect.union(other);
                // The bigger rectangle may now reach entries already checked.
                i = 0;
            } else {
                i += 1;
            }
        }
        self.rects.push(rect);
    }

    /// Adds every rectangle of another region.
    pub fn add_region(&mut self, other: &Region) {
        for &r in &other.rects {
            self.add(r);
        }
    }

    /// The rectangles, in no particular order.
    pub fn rects(&self) -> &[Rect] {
        &self.rects
    }

    /// True when nothing has to be redrawn.
    pub fn is_empty(&self) -> bool {
        self.rects.is_empty()
    }

    /// Forgets every area.
    pub fn clear(&mut self) {
        self.rects.clear();
    }

    /// Returns the current rectangles and leaves the region empty.
    pub fn take(&mut self) -> Vec<Rect> {
        core::mem::take(&mut self.rects)
    }

    /// The smallest rectangle that holds everything.
    pub fn bounds(&self) -> Rect {
        self.rects.iter().fold(Rect::EMPTY, |a, &r| a.union(r))
    }

    /// True when `rect` touches any damaged area.
    pub fn intersects(&self, rect: Rect) -> bool {
        self.rects.iter().any(|r| r.intersects(rect))
    }

    /// Removes everything outside `bounds`, usually the screen.
    pub fn clip(&mut self, bounds: Rect) {
        for r in &mut self.rects {
            *r = r.intersect(bounds);
        }
        self.rects.retain(|r| !r.is_empty());
    }
}
