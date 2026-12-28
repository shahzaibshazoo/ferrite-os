//! Points, integer pixel rectangles and floating point rectangles.
//!
//! Integer arithmetic saturates and no function panics, so rectangles that come
//! from another process can be used as they are.

/// A point in logical or device coordinates, depending on where it is used.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Point {
    /// Horizontal position, growing to the right.
    pub x: f32,
    /// Vertical position, growing downwards.
    pub y: f32,
}

impl Point {
    /// A point from its two coordinates.
    pub const fn new(x: f32, y: f32) -> Point {
        Point { x, y }
    }

    pub(crate) fn is_finite(self) -> bool {
        self.x.is_finite() && self.y.is_finite()
    }
}

/// A rectangle of whole pixels. It covers `x..x + w` and `y..y + h`.
///
/// A rectangle with a width or height of zero or less is empty.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rect {
    /// Left edge.
    pub x: i32,
    /// Top edge.
    pub y: i32,
    /// Width.
    pub w: i32,
    /// Height.
    pub h: i32,
}

fn span(a: i32, b: i32) -> i32 {
    (i64::from(b) - i64::from(a)).clamp(0, i64::from(i32::MAX)) as i32
}

impl Rect {
    /// The empty rectangle at the origin.
    pub const EMPTY: Rect = Rect::new(0, 0, 0, 0);

    /// A rectangle from its corner and size.
    pub const fn new(x: i32, y: i32, w: i32, h: i32) -> Rect {
        Rect { x, y, w, h }
    }

    /// A rectangle at the origin with the given size.
    pub const fn from_size(w: i32, h: i32) -> Rect {
        Rect::new(0, 0, w, h)
    }

    /// A rectangle from left, top, right and bottom edges. Right and bottom are
    /// exclusive. Edges in the wrong order give an empty rectangle.
    pub fn from_edges(left: i32, top: i32, right: i32, bottom: i32) -> Rect {
        Rect::new(left, top, span(left, right), span(top, bottom))
    }

    /// True when the rectangle covers no pixel.
    pub const fn is_empty(&self) -> bool {
        self.w <= 0 || self.h <= 0
    }

    /// First column to the right of the rectangle.
    pub fn right(&self) -> i32 {
        self.x.saturating_add(self.w.max(0))
    }

    /// First line below the rectangle.
    pub fn bottom(&self) -> i32 {
        self.y.saturating_add(self.h.max(0))
    }

    /// Number of pixels covered.
    pub fn area(&self) -> i64 {
        i64::from(self.w.max(0)) * i64::from(self.h.max(0))
    }

    /// True when the pixel at `x`, `y` is inside.
    pub fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.x && y >= self.y && x < self.right() && y < self.bottom()
    }

    /// True when `other` lies completely inside. An empty `other` is inside
    /// every rectangle.
    pub fn contains_rect(&self, other: Rect) -> bool {
        other.is_empty()
            || (other.x >= self.x
                && other.y >= self.y
                && other.right() <= self.right()
                && other.bottom() <= self.bottom())
    }

    /// True when the two rectangles share at least one pixel.
    pub fn intersects(&self, other: Rect) -> bool {
        !self.intersect(other).is_empty()
    }

    /// The pixels both rectangles cover, or [`Rect::EMPTY`].
    pub fn intersect(&self, other: Rect) -> Rect {
        if self.is_empty() || other.is_empty() {
            return Rect::EMPTY;
        }
        let r = Rect::from_edges(
            self.x.max(other.x),
            self.y.max(other.y),
            self.right().min(other.right()),
            self.bottom().min(other.bottom()),
        );
        if r.is_empty() { Rect::EMPTY } else { r }
    }

    /// The smallest rectangle that holds both. Empty rectangles are ignored.
    pub fn union(&self, other: Rect) -> Rect {
        if self.is_empty() {
            return other;
        }
        if other.is_empty() {
            return *self;
        }
        Rect::from_edges(
            self.x.min(other.x),
            self.y.min(other.y),
            self.right().max(other.right()),
            self.bottom().max(other.bottom()),
        )
    }

    /// Shrinks every side by `d`. A negative `d` grows the rectangle.
    pub fn inset(&self, d: i32) -> Rect {
        self.inset_edges(d, d, d, d)
    }

    /// Shrinks each side by its own amount.
    pub fn inset_edges(&self, left: i32, top: i32, right: i32, bottom: i32) -> Rect {
        Rect::from_edges(
            self.x.saturating_add(left),
            self.y.saturating_add(top),
            self.right().saturating_sub(right),
            self.bottom().saturating_sub(bottom),
        )
    }

    /// The same rectangle moved by `dx`, `dy`.
    pub fn offset(&self, dx: i32, dy: i32) -> Rect {
        Rect::new(
            self.x.saturating_add(dx),
            self.y.saturating_add(dy),
            self.w,
            self.h,
        )
    }

    /// A rectangle of the given size in the middle of this one.
    pub fn centered(&self, w: i32, h: i32) -> Rect {
        Rect::new(
            self.x.saturating_add((self.w.saturating_sub(w)) / 2),
            self.y.saturating_add((self.h.saturating_sub(h)) / 2),
            w,
            h,
        )
    }

    /// Cuts a strip of width `n` off the left. Returns the strip and the rest.
    pub fn split_left(&self, n: i32) -> (Rect, Rect) {
        let n = n.clamp(0, self.w.max(0));
        (
            Rect::new(self.x, self.y, n, self.h),
            Rect::new(self.x.saturating_add(n), self.y, self.w.max(0) - n, self.h),
        )
    }

    /// Cuts a strip of width `n` off the right. Returns the strip and the rest.
    pub fn split_right(&self, n: i32) -> (Rect, Rect) {
        let n = n.clamp(0, self.w.max(0));
        let (rest, strip) = self.split_left(self.w.max(0) - n);
        (strip, rest)
    }

    /// Cuts a strip of height `n` off the top. Returns the strip and the rest.
    pub fn split_top(&self, n: i32) -> (Rect, Rect) {
        let n = n.clamp(0, self.h.max(0));
        (
            Rect::new(self.x, self.y, self.w, n),
            Rect::new(self.x, self.y.saturating_add(n), self.w, self.h.max(0) - n),
        )
    }

    /// Cuts a strip of height `n` off the bottom. Returns the strip and the rest.
    pub fn split_bottom(&self, n: i32) -> (Rect, Rect) {
        let n = n.clamp(0, self.h.max(0));
        let (rest, strip) = self.split_top(self.h.max(0) - n);
        (strip, rest)
    }
}

impl From<fe_abi::sys::Rect> for Rect {
    fn from(r: fe_abi::sys::Rect) -> Rect {
        Rect::new(r.x, r.y, r.w, r.h)
    }
}

impl From<Rect> for fe_abi::sys::Rect {
    fn from(r: Rect) -> fe_abi::sys::Rect {
        fe_abi::sys::Rect {
            x: r.x,
            y: r.y,
            w: r.w,
            h: r.h,
        }
    }
}

/// Rounds to the nearest whole number, halves upwards. Rounding the same way on
/// both sides of zero keeps shapes stable when they are moved.
pub(crate) fn round(v: f32) -> i32 {
    libm::floorf(v + 0.5) as i32
}

/// A rectangle with fractional position and size.
///
/// It is empty unless both sizes are greater than zero, so a NaN size also
/// makes it empty.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RectF {
    /// Left edge.
    pub x: f32,
    /// Top edge.
    pub y: f32,
    /// Width.
    pub w: f32,
    /// Height.
    pub h: f32,
}

impl RectF {
    /// A rectangle from its corner and size.
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> RectF {
        RectF { x, y, w, h }
    }

    /// A rectangle from left, top, right and bottom edges.
    pub fn from_edges(left: f32, top: f32, right: f32, bottom: f32) -> RectF {
        RectF::new(left, top, (right - left).max(0.0), (bottom - top).max(0.0))
    }

    /// True when the rectangle has no area.
    pub fn is_empty(&self) -> bool {
        !(self.w > 0.0 && self.h > 0.0)
    }

    /// Right edge.
    pub fn right(&self) -> f32 {
        self.x + self.w
    }

    /// Bottom edge.
    pub fn bottom(&self) -> f32 {
        self.y + self.h
    }

    /// The middle of the rectangle.
    pub fn center(&self) -> Point {
        Point::new(self.x + self.w * 0.5, self.y + self.h * 0.5)
    }

    /// True when the point is inside.
    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x && y >= self.y && x < self.right() && y < self.bottom()
    }

    /// The area both cover, possibly empty.
    pub fn intersect(&self, other: RectF) -> RectF {
        RectF::from_edges(
            self.x.max(other.x),
            self.y.max(other.y),
            self.right().min(other.right()),
            self.bottom().min(other.bottom()),
        )
    }

    /// The smallest rectangle that holds both. Empty rectangles are ignored.
    pub fn union(&self, other: RectF) -> RectF {
        if self.is_empty() {
            return other;
        }
        if other.is_empty() {
            return *self;
        }
        RectF::from_edges(
            self.x.min(other.x),
            self.y.min(other.y),
            self.right().max(other.right()),
            self.bottom().max(other.bottom()),
        )
    }

    /// Shrinks every side by `d`. A negative `d` grows the rectangle.
    pub fn inset(&self, d: f32) -> RectF {
        RectF::new(
            self.x + d,
            self.y + d,
            (self.w - 2.0 * d).max(0.0),
            (self.h - 2.0 * d).max(0.0),
        )
    }

    /// The same rectangle moved by `dx`, `dy`.
    pub fn offset(&self, dx: f32, dy: f32) -> RectF {
        RectF::new(self.x + dx, self.y + dy, self.w, self.h)
    }

    /// Cuts a strip of width `n` off the left. Returns the strip and the rest.
    pub fn split_left(&self, n: f32) -> (RectF, RectF) {
        // Not `clamp`: a NaN size must not panic.
        #[allow(clippy::manual_clamp)]
        let n = n.max(0.0).min(self.w.max(0.0));
        (
            RectF::new(self.x, self.y, n, self.h),
            RectF::new(self.x + n, self.y, self.w - n, self.h),
        )
    }

    /// Cuts a strip of width `n` off the right. Returns the strip and the rest.
    pub fn split_right(&self, n: f32) -> (RectF, RectF) {
        // Not `clamp`: a NaN size must not panic.
        #[allow(clippy::manual_clamp)]
        let n = n.max(0.0).min(self.w.max(0.0));
        let (rest, strip) = self.split_left(self.w - n);
        (strip, rest)
    }

    /// Cuts a strip of height `n` off the bottom. Returns the strip and the rest.
    pub fn split_bottom(&self, n: f32) -> (RectF, RectF) {
        // Not `clamp`: a NaN size must not panic.
        #[allow(clippy::manual_clamp)]
        let n = n.max(0.0).min(self.h.max(0.0));
        let (rest, strip) = self.split_top(self.h - n);
        (strip, rest)
    }

    /// Cuts a strip of height `n` off the top. Returns the strip and the rest.
    pub fn split_top(&self, n: f32) -> (RectF, RectF) {
        // Not `clamp`: a NaN size must not panic.
        #[allow(clippy::manual_clamp)]
        let n = n.max(0.0).min(self.h.max(0.0));
        (
            RectF::new(self.x, self.y, self.w, n),
            RectF::new(self.x, self.y + n, self.w, self.h - n),
        )
    }

    /// The pixel rectangle with every edge rounded to the nearest pixel.
    /// Rectangles that touch stay touching and never overlap.
    pub fn round(&self) -> Rect {
        if self.is_empty() {
            return Rect::EMPTY;
        }
        Rect::from_edges(
            round(self.x),
            round(self.y),
            round(self.right()),
            round(self.bottom()),
        )
    }

    /// The smallest pixel rectangle that holds every partly covered pixel.
    pub fn round_out(&self) -> Rect {
        if self.is_empty() {
            return Rect::EMPTY;
        }
        Rect::from_edges(
            libm::floorf(self.x) as i32,
            libm::floorf(self.y) as i32,
            libm::ceilf(self.right()) as i32,
            libm::ceilf(self.bottom()) as i32,
        )
    }
}

impl From<Rect> for RectF {
    fn from(r: Rect) -> RectF {
        RectF::new(r.x as f32, r.y as f32, r.w.max(0) as f32, r.h.max(0) as f32)
    }
}
