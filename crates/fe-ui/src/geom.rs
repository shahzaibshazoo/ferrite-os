//! Logical geometry, spacing, sizing, and coordinate conversion primitives.

use core::ops::{Add, Sub};

pub use fe_gfx::{Color, Point, Rect, RectF, Region};

/// Rounds a logical coordinate to the nearest whole number without `std`.
pub fn round_f32(v: f32) -> f32 {
    if !v.is_finite() || v.abs() >= 8_388_608.0 {
        return v;
    }
    if v >= 0.0 {
        ((v + 0.5) as i64) as f32
    } else {
        ((v - 0.5) as i64) as f32
    }
}

/// Computes the floor of a coordinate without `std`.
pub fn floor_f32(v: f32) -> f32 {
    if !v.is_finite() || v.abs() >= 8_388_608.0 {
        return v;
    }
    let i = v as i64;
    let f = i as f32;
    if v < f { (i - 1) as f32 } else { f }
}

/// Computes the ceiling of a coordinate without `std`.
pub fn ceil_f32(v: f32) -> f32 {
    if !v.is_finite() || v.abs() >= 8_388_608.0 {
        return v;
    }
    let i = v as i64;
    let f = i as f32;
    if v > f { (i + 1) as f32 } else { f }
}

/// Computes `e^(-x)` for `x >= 0` without `std` or `libm`.
///
/// Returns `1.0` for `x <= 0.0`, `0.0` for `x >= 88.0` or `NaN`.
pub fn exp_neg_f32(x: f32) -> f32 {
    if x.is_nan() {
        return 0.0;
    }
    if x <= 0.0 {
        return 1.0;
    }
    if x >= 88.0 || !x.is_finite() {
        return 0.0;
    }
    const LN2: f64 = core::f64::consts::LN_2;
    let xd = x as f64;
    let k = (xd / LN2) as u32;
    let r = xd - (k as f64) * LN2;
    // Degree-9 Horner evaluation of e^(-r) on [0, ln 2), accurate to full f32 precision.
    let poly = 1.0
        - r * (1.0
            - r * (0.5
                - r * (1.0 / 6.0
                    - r * (1.0 / 24.0
                        - r * (1.0 / 120.0
                            - r * (1.0 / 720.0
                                - r * (1.0 / 5040.0
                                    - r * (1.0 / 40320.0 - r * (1.0 / 362880.0)))))))));
    let pow2_neg_k = f64::from_bits((1023_u64.saturating_sub(k as u64)) << 52);
    (poly * pow2_neg_k) as f32
}

/// A two-dimensional offset or delta in logical pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Vec2 {
    /// Horizontal component, growing right.
    pub x: f32,
    /// Vertical component, growing down.
    pub y: f32,
}

impl Vec2 {
    /// Zero vector.
    pub const ZERO: Vec2 = Vec2 { x: 0.0, y: 0.0 };

    /// Creates a vector from `x` and `y`.
    pub const fn new(x: f32, y: f32) -> Vec2 {
        Vec2 { x, y }
    }

    /// Creates a vector with both components set to `v`.
    pub const fn splat(v: f32) -> Vec2 {
        Vec2 { x: v, y: v }
    }

    /// Scales both components by `factor`.
    pub fn scale(self, factor: f32) -> Vec2 {
        Vec2::new(self.x * factor, self.y * factor)
    }

    /// Component-wise clamp between `min` and `max`.
    pub fn clamp(self, min: Vec2, max: Vec2) -> Vec2 {
        Vec2::new(self.x.max(min.x).min(max.x), self.y.max(min.y).min(max.y))
    }
}

impl Add for Vec2 {
    type Output = Vec2;

    fn add(self, rhs: Vec2) -> Vec2 {
        Vec2::new(self.x + rhs.x, self.y + rhs.y)
    }
}

impl Sub for Vec2 {
    type Output = Vec2;

    fn sub(self, rhs: Vec2) -> Vec2 {
        Vec2::new(self.x - rhs.x, self.y - rhs.y)
    }
}

/// Width and height in logical pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Size {
    /// Width in logical pixels.
    pub w: f32,
    /// Height in logical pixels.
    pub h: f32,
}

impl Size {
    /// Zero size.
    pub const ZERO: Size = Size { w: 0.0, h: 0.0 };

    /// Creates a size from width and height.
    pub const fn new(w: f32, h: f32) -> Size {
        Size { w, h }
    }

    /// Creates a square size.
    pub const fn splat(side: f32) -> Size {
        Size { w: side, h: side }
    }

    /// Returns true when width or height is zero or negative.
    pub fn is_empty(self) -> bool {
        !(self.w > 0.0 && self.h > 0.0)
    }

    /// Component-wise maximum.
    pub fn max(self, other: Size) -> Size {
        Size::new(self.w.max(other.w), self.h.max(other.h))
    }

    /// Component-wise minimum.
    pub fn min(self, other: Size) -> Size {
        Size::new(self.w.min(other.w), self.h.min(other.h))
    }

    /// Places a rectangle of this size at `origin`.
    pub const fn to_rect_at(self, origin: Point) -> RectF {
        RectF::new(origin.x, origin.y, self.w, self.h)
    }
}

/// Insets or padding on the four sides of a rectangle in logical pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Edges {
    /// Left inset.
    pub left: f32,
    /// Top inset.
    pub top: f32,
    /// Right inset.
    pub right: f32,
    /// Bottom inset.
    pub bottom: f32,
}

impl Edges {
    /// Zero insets on all sides.
    pub const ZERO: Edges = Edges {
        left: 0.0,
        top: 0.0,
        right: 0.0,
        bottom: 0.0,
    };

    /// Equal inset on all four sides.
    pub const fn all(v: f32) -> Edges {
        Edges {
            left: v,
            top: v,
            right: v,
            bottom: v,
        }
    }

    /// Symmetric horizontal and vertical insets.
    pub const fn xy(horizontal: f32, vertical: f32) -> Edges {
        Edges {
            left: horizontal,
            top: vertical,
            right: horizontal,
            bottom: vertical,
        }
    }

    /// Explicit insets for each side.
    pub const fn new(left: f32, top: f32, right: f32, bottom: f32) -> Edges {
        Edges {
            left,
            top,
            right,
            bottom,
        }
    }

    /// Sum of left and right insets.
    pub fn horizontal(self) -> f32 {
        self.left + self.right
    }

    /// Sum of top and bottom insets.
    pub fn vertical(self) -> f32 {
        self.top + self.bottom
    }

    /// Shrinks `rect` inward by these edges, clamping width and height at zero.
    pub fn inset_rect(self, rect: RectF) -> RectF {
        RectF::new(
            rect.x + self.left,
            rect.y + self.top,
            (rect.w - self.horizontal()).max(0.0),
            (rect.h - self.vertical()).max(0.0),
        )
    }

    /// Expands `rect` outward by these edges.
    pub fn expand_rect(self, rect: RectF) -> RectF {
        RectF::new(
            rect.x - self.left,
            rect.y - self.top,
            (rect.w + self.horizontal()).max(0.0),
            (rect.h + self.vertical()).max(0.0),
        )
    }
}

/// Primary axis of a linear layout container.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Direction {
    /// Items flow left to right.
    Horizontal,
    /// Items flow top to bottom.
    #[default]
    Vertical,
}

/// Alignment along the primary axis of a container.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum MainAlign {
    /// Pack items at the leading edge.
    #[default]
    Start,
    /// Center items along the main axis.
    Center,
    /// Pack items at the trailing edge.
    End,
    /// Distribute remaining space evenly between items.
    SpaceBetween,
    /// Distribute remaining space evenly around items.
    SpaceAround,
}

/// Alignment along the perpendicular axis of a container.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum CrossAlign {
    /// Align to the leading edge of the cross axis.
    #[default]
    Start,
    /// Center along the cross axis.
    Center,
    /// Align to the trailing edge of the cross axis.
    End,
    /// Stretch to fill the cross axis.
    Stretch,
}

/// Sizing mode for one axis of a widget or container.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Length {
    /// Fit to intrinsic content size.
    #[default]
    Auto,
    /// Exact size in logical pixels.
    Fixed(f32),
    /// Flexible share of remaining space with a relative weight.
    Fill(f32),
    /// Fraction of the available parent span in `0.0..=1.0`.
    Fraction(f32),
}

impl Length {
    /// Resolves this length against an available span and intrinsic fallback.
    pub fn resolve(self, available: f32, intrinsic: f32) -> f32 {
        match self {
            Length::Auto => intrinsic.max(0.0),
            Length::Fixed(px) => px.max(0.0),
            Length::Fill(_) => available.max(0.0),
            Length::Fraction(frac) => (available * frac.clamp(0.0, 1.0)).max(0.0),
        }
    }
}

/// Minimum and maximum size bounds passed during layout.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Constraints {
    /// Minimum allowed size.
    pub min: Size,
    /// Maximum allowed size.
    pub max: Size,
}

impl Constraints {
    /// Unbounded constraints starting at zero.
    pub const UNBOUNDED: Constraints = Constraints {
        min: Size::ZERO,
        max: Size::new(f32::INFINITY, f32::INFINITY),
    };

    /// Exact constraints forcing a single size.
    pub const fn tight(size: Size) -> Constraints {
        Constraints {
            min: size,
            max: size,
        }
    }

    /// Loose constraints from zero up to `max`.
    pub const fn loose(max: Size) -> Constraints {
        Constraints {
            min: Size::ZERO,
            max,
        }
    }

    /// Clamps `size` to satisfy these constraints.
    pub fn constrain(self, size: Size) -> Size {
        Size::new(
            size.w.max(self.min.w).min(self.max.w),
            size.h.max(self.min.h).min(self.max.h),
        )
    }

    /// Subtracts padding edges from both min and max bounds.
    pub fn deflate(self, edges: Edges) -> Constraints {
        let h = edges.horizontal();
        let v = edges.vertical();
        Constraints {
            min: Size::new((self.min.w - h).max(0.0), (self.min.h - v).max(0.0)),
            max: Size::new((self.max.w - h).max(0.0), (self.max.h - v).max(0.0)),
        }
    }
}

impl Default for Constraints {
    fn default() -> Constraints {
        Constraints::UNBOUNDED
    }
}

/// Converts a logical rectangle to a pixel-snapped device rectangle covering all touched pixels.
pub fn scale_rect(logical: RectF, scale: f32) -> Rect {
    if logical.is_empty() || !(scale > 0.0 && scale.is_finite()) {
        return Rect::EMPTY;
    }
    RectF::new(
        logical.x * scale,
        logical.y * scale,
        logical.w * scale,
        logical.h * scale,
    )
    .round_out()
}

/// Converts an `fe-gfx` pixel rectangle to an `fe-display` protocol rectangle.
pub const fn to_display_rect(r: Rect) -> fe_display::Rect {
    fe_display::Rect {
        x: r.x,
        y: r.y,
        w: r.w,
        h: r.h,
    }
}

/// Converts an `fe-display` protocol rectangle to an `fe-gfx` pixel rectangle.
pub const fn from_display_rect(r: fe_display::Rect) -> Rect {
    Rect::new(r.x, r.y, r.w, r.h)
}
