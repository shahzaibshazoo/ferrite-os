//! Light vertical hinting without bytecode.
//!
//! Only vertical positions change, so advances and line breaks are the same at
//! every size. Two things are done, both as a monotonic mapping of the y
//! coordinate, which keeps shapes continuous:
//!
//! 1. The baseline, x height, capital height, ascender and descender of the
//!    font land on whole pixels, and overshoots too small to show are removed.
//! 2. Horizontal strokes of the glyph at hand (bars, bowls tops and bottoms)
//!    are moved to whole pixels, so they fill one row instead of two grey ones.

use alloc::vec::Vec;

use crate::outline::Outline;

/// Heights of a font in font units, measured when it is loaded.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Zones {
    pub(crate) units_per_em: f32,
    /// Bottom of letters like p, negative.
    pub(crate) descender: f32,
    pub(crate) x_height: f32,
    pub(crate) cap_height: f32,
    /// Top of letters like d.
    pub(crate) ascender: f32,
    /// How far round letters reach below the baseline and above the heights.
    pub(crate) base_overshoot: f32,
    pub(crate) x_overshoot: f32,
    pub(crate) cap_overshoot: f32,
}

/// Above these sizes pixels are small enough for plain scaling.
const ZONE_LIMIT: f32 = 64.0;
const STEM_LIMIT: f32 = 40.0;

/// Most stems one glyph is snapped by. Latin glyphs have at most a handful.
const MAX_STEMS: usize = 24;
/// Most horizontal edges looked at, so hostile glyphs stay cheap.
const MAX_EDGES: usize = 96;

#[derive(Clone, Copy, Debug)]
struct Node {
    /// Position in font units.
    from: f32,
    /// Position in pixels above the baseline.
    to: f32,
}

/// A piecewise linear mapping from font units to pixels, upwards positive.
#[derive(Debug)]
pub(crate) struct VerticalMap {
    scale: f32,
    /// Sorted by `from`, with `to` never decreasing.
    nodes: Vec<Node>,
}

fn round_up_from(v: f32, threshold: f32) -> f32 {
    libm::floorf(v + 1.0 - threshold)
}

impl VerticalMap {
    /// Plain scaling.
    pub(crate) fn linear(scale: f32) -> VerticalMap {
        VerticalMap {
            scale,
            nodes: Vec::new(),
        }
    }

    /// Zone alignment for a text size in pixels.
    pub(crate) fn zones(zones: &Zones, size: f32) -> VerticalMap {
        let scale = size / zones.units_per_em;
        let mut map = VerticalMap::linear(scale);
        if size > ZONE_LIMIT {
            return map;
        }
        let round = |v: f32| libm::roundf(v * scale);
        // The x height is rounded up more readily than down, small text reads
        // better with taller lower case letters.
        let x = round_up_from(zones.x_height * scale, 0.4);
        let cap = round(zones.cap_height).max(x);
        // An overshoot shows only once it is most of a pixel.
        let over = |v: f32| {
            let px = v * scale;
            if px >= 0.6 { libm::roundf(px) } else { 0.0 }
        };
        map.add(zones.descender, round(zones.descender));
        map.add(-zones.base_overshoot, -over(zones.base_overshoot));
        map.add(0.0, 0.0);
        map.add(zones.x_height, x);
        map.add(
            zones.x_height + zones.x_overshoot,
            x + over(zones.x_overshoot),
        );
        map.add(zones.cap_height, cap);
        map.add(
            zones.cap_height + zones.cap_overshoot,
            cap + over(zones.cap_overshoot),
        );
        map.add(zones.ascender, round(zones.ascender).max(cap));
        map
    }

    /// Whether a node can be inserted without breaking the order.
    fn fits(&self, from: f32, to: f32) -> bool {
        let at = self.nodes.partition_point(|n| n.from < from);
        let below = at.checked_sub(1).map(|i| self.nodes[i]);
        let above = self.nodes.get(at);
        !above.is_some_and(|n| n.from == from || n.to < to) && !below.is_some_and(|n| n.to > to)
    }

    /// Insert a node unless it would break the order.
    fn add(&mut self, from: f32, to: f32) {
        if self.fits(from, to) {
            let at = self.nodes.partition_point(|n| n.from < from);
            self.nodes.insert(at, Node { from, to });
        }
    }

    /// The pixel position of a height given in font units.
    pub(crate) fn map(&self, y: f32) -> f32 {
        let at = self.nodes.partition_point(|n| n.from <= y);
        let below = at.checked_sub(1).map(|i| self.nodes[i]);
        match (below, self.nodes.get(at)) {
            (Some(a), Some(b)) => a.to + (b.to - a.to) * (y - a.from) / (b.from - a.from),
            (Some(a), None) => a.to + (y - a.from) * self.scale,
            (None, Some(b)) => b.to + (y - b.from) * self.scale,
            (None, None) => y * self.scale,
        }
    }

    /// Refine the mapping so that the horizontal strokes of `outline` (in font
    /// units) fill whole pixel rows.
    pub(crate) fn snap_stems(&mut self, outline: &Outline, zones: &Zones) {
        if zones.units_per_em * self.scale > STEM_LIMIT {
            return;
        }
        let stems = find_stems(outline, zones.units_per_em);
        // The top of the last stem handled, in font units and pixels.
        let mut previous: Option<(f32, f32)> = None;
        for (bottom, top) in stems {
            let thickness = (top - bottom) * self.scale;
            let width = round_up_from(thickness, 0.6).max(1.0);
            let in_zone = |y: f32, low: f32, over: f32| y >= low - 2.0 && y <= low + over + 2.0;
            let top_zone = in_zone(top, zones.x_height, zones.x_overshoot)
                || in_zone(top, zones.cap_height, zones.cap_overshoot)
                || in_zone(top, zones.ascender, zones.x_overshoot);
            let bottom_zone = in_zone(bottom, -zones.base_overshoot, zones.base_overshoot)
                || in_zone(bottom, zones.descender, zones.base_overshoot);

            let (mut low, mut high) = if top_zone {
                let high = self.map(top);
                (high - width, high)
            } else if bottom_zone {
                let low = self.map(bottom);
                (low, low + width)
            } else {
                let centre = (self.map(bottom) + self.map(top)) * 0.5;
                let low = libm::roundf(centre - width * 0.5);
                (low, low + width)
            };
            // Keep at least one empty row between strokes that are apart in
            // the design, or letters like e close up. Strokes on a zone stay.
            if let Some((design, pixel)) = previous
                && bottom > design
                && low < pixel + 1.0
                && !top_zone
                && !bottom_zone
                && self.fits(bottom, low + 1.0)
                && self.fits(top, high + 1.0)
            {
                (low, high) = (low + 1.0, high + 1.0);
            }

            // Edges that already sit on a zone node keep the zone position.
            self.add(bottom, low);
            self.add(top, high);
            previous = Some((top, self.map(top)));
        }
    }
}

/// Glyphs with more contours than this are left as they are.
const MAX_PARTS: usize = 32;

/// Bounding box of a contour, in font units.
#[derive(Clone, Copy)]
struct Part {
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    /// Index of the first point and one past the last.
    points: (usize, usize),
    /// No other contour lies inside this one.
    solid: bool,
}

impl Part {
    fn contains(&self, other: &Part) -> bool {
        self.x0 <= other.x0 && self.x1 >= other.x1 && self.y0 <= other.y0 && self.y1 >= other.y1
    }
}

/// The outer contours of a glyph, from the lowest up. Holes are left out.
fn outer_parts(outline: &Outline) -> Vec<Part> {
    if !(2..=MAX_PARTS).contains(&outline.contour_count()) {
        return Vec::new();
    }
    let mut first = 0;
    let parts: Vec<Part> = outline
        .contours()
        .map(|contour| {
            let mut part = Part {
                x0: f32::INFINITY,
                y0: f32::INFINITY,
                x1: f32::NEG_INFINITY,
                y1: f32::NEG_INFINITY,
                points: (first, first + contour.len()),
                solid: true,
            };
            first += contour.len();
            for p in contour {
                (part.x0, part.y0) = (part.x0.min(p.x), part.y0.min(p.y));
                (part.x1, part.y1) = (part.x1.max(p.x), part.y1.max(p.y));
            }
            part
        })
        .collect();
    let mut outer: Vec<Part> = parts
        .iter()
        .enumerate()
        .filter(|&(i, a)| {
            // Of two equal boxes the first one counts.
            !parts
                .iter()
                .enumerate()
                .any(|(j, b)| j != i && b.contains(a) && (j < i || !a.contains(b)))
        })
        .map(|(i, a)| Part {
            solid: !parts
                .iter()
                .enumerate()
                .any(|(j, b)| j != i && a.contains(b)),
            ..*a
        })
        .collect();
    outer.sort_by(|a, b| a.y0.total_cmp(&b.y0));
    outer
}

impl VerticalMap {
    /// Move the pixel position of a height up to `to`, taking everything
    /// above along where needed.
    fn raise(&mut self, from: f32, to: f32) {
        let to = to.max(self.map(from));
        let at = self.nodes.partition_point(|n| n.from < from);
        match self.nodes.get_mut(at) {
            Some(node) if node.from == from => node.to = to,
            _ => self.nodes.insert(at, Node { from, to }),
        }
        for node in &mut self.nodes[at + 1..] {
            node.to = node.to.max(to);
        }
    }

    /// The same downwards.
    fn lower(&mut self, from: f32, to: f32) {
        let to = to.min(self.map(from));
        let at = self.nodes.partition_point(|n| n.from < from);
        match self.nodes.get_mut(at) {
            Some(node) if node.from == from => node.to = to,
            _ => self.nodes.insert(at, Node { from, to }),
        }
        for node in &mut self.nodes[..at] {
            node.to = node.to.min(to);
        }
    }

    /// Keep an empty pixel row between parts of a glyph that are drawn one
    /// above the other, such as the dot and stem of an i or an accent and its
    /// letter. Without it small text turns an i into an l.
    pub(crate) fn separate_parts(&mut self, outline: &Outline, zones: &Zones) {
        if zones.units_per_em * self.scale > STEM_LIMIT {
            return;
        }
        let parts = outer_parts(outline);
        for (i, upper) in parts.iter().enumerate() {
            for lower in &parts[..i] {
                if lower.y1 >= upper.y0 || lower.x0 >= upper.x1 || upper.x0 >= lower.x1 {
                    continue;
                }
                // A faint remainder of ink in a row is as good as empty.
                if lower.y1 < 0.0 {
                    // The lower part hangs under the line: move it down and
                    // leave the letter where it is.
                    let top = libm::floorf(self.map(upper.y0) + 0.3) - 1.0;
                    if self.map(lower.y1) > top + 0.3 {
                        let bottom = libm::roundf(self.map(lower.y0)).min(top - 1.0);
                        self.lower(lower.y1, top);
                        self.lower(lower.y0, bottom);
                    }
                } else {
                    let bottom = libm::ceilf(self.map(lower.y1) - 0.3) + 1.0;
                    if self.map(upper.y0) < bottom - 0.3 {
                        let top = libm::roundf(self.map(upper.y1)).max(bottom + 1.0);
                        self.raise(upper.y0, bottom);
                        self.raise(upper.y1, top);
                    }
                }
            }
        }
    }
}

/// Dots further apart than this many pixels stay two without help.
const CLEAR_GAP: f32 = 1.5;

/// Snap small parts that sit side by side, such as the dots of a diaeresis or
/// the strokes of a quotation mark, to whole columns with a clear one between
/// them. Only the drawing moves, the advance stays.
///
/// `offset` is the fraction of a pixel the glyph origin is moved by.
pub(crate) fn separate_dots(outline: &mut Outline, scale: f32, offset: f32) {
    let parts = outer_parts(outline);
    // Larger than this and a part is a letter shape, not a dot. A ring is left
    // alone too, its hole would not move with it.
    let small = |p: &Part| p.solid && (p.x1 - p.x0) * scale <= 3.0 && (p.y1 - p.y0) * scale <= 4.5;
    let mut dots: Vec<Part> = parts.into_iter().filter(small).collect();
    dots.sort_by(|a, b| a.x0.total_cmp(&b.x0));

    let mut used = [false; MAX_PARTS];
    for i in 0..dots.len() {
        if used[i] {
            continue;
        }
        // The dots in the same row as this one, left to right.
        let mut row: Vec<Part> = Vec::new();
        row.push(dots[i]);
        for (j, dot) in dots.iter().enumerate().skip(i + 1) {
            let last = row[row.len() - 1];
            let same_height = dot.y0 < dots[i].y1 && dots[i].y0 < dot.y1;
            if !used[j] && same_height && dot.x0 > last.x1 {
                used[j] = true;
                row.push(*dot);
            }
        }
        // Parts that are well apart, like the dots of an ellipsis, cannot run
        // together and are better left at their true weight.
        let tight = row
            .windows(2)
            .any(|w| (w[1].x0 - w[0].x1) * scale < CLEAR_GAP);
        if !tight {
            continue;
        }
        let width = |p: &Part| libm::roundf((p.x1 - p.x0) * scale).max(1.0);
        let gap = |a: &Part, b: &Part| libm::roundf((b.x0 - a.x1) * scale).max(1.0);
        let total: f32 = row.iter().map(width).sum::<f32>()
            + row.windows(2).map(|w| gap(&w[0], &w[1])).sum::<f32>();
        let centre = (row[0].x0 + row[row.len() - 1].x1) * 0.5 * scale + offset;
        let mut left = libm::roundf(centre - total * 0.5);
        for (k, part) in row.iter().enumerate() {
            let w = width(part);
            let span = part.x1 - part.x0;
            if span > 0.0 {
                for p in &mut outline.points_mut()[part.points.0..part.points.1] {
                    p.x = (left + (p.x - part.x0) / span * w - offset) / scale;
                }
            }
            if let Some(next) = row.get(k + 1) {
                left += w + gap(part, next);
            }
        }
    }
}

/// A flat part of the outline.
#[derive(Clone, Copy)]
struct Edge {
    y: f32,
    left: f32,
    right: f32,
    /// Ink lies below this edge.
    top: bool,
}

/// Pairs of horizontal edges with ink between them, as `(bottom, top)` in font
/// units, from the lowest up.
fn find_stems(outline: &Outline, units_per_em: f32) -> Vec<(f32, f32)> {
    let shortest = units_per_em * 0.02;
    // Thicker than this is a filled shape and not a stroke.
    let thickest = units_per_em * 0.17;

    let mut edges: Vec<Edge> = Vec::new();
    'contours: for contour in outline.contours() {
        for (i, &a) in contour.iter().enumerate() {
            let b = contour[(i + 1) % contour.len()];
            // Flat lines, and the control legs at the top or bottom of a
            // curve, both show as two neighbours at the same height.
            if (a.y - b.y).abs() > 0.5 || (a.x - b.x).abs() < shortest {
                continue;
            }
            if !a.on_curve && !b.on_curve {
                continue;
            }
            // TrueType contours run clockwise around ink, so going right
            // means the ink is below.
            let edge = Edge {
                y: a.y,
                left: a.x.min(b.x),
                right: a.x.max(b.x),
                top: b.x > a.x,
            };
            let same = edges
                .iter()
                .position(|e| e.top == edge.top && (e.y - edge.y).abs() < 1.0);
            match same {
                Some(i) => {
                    edges[i].left = edges[i].left.min(edge.left);
                    edges[i].right = edges[i].right.max(edge.right);
                }
                None if edges.len() < MAX_EDGES => edges.push(edge),
                None => break 'contours,
            }
        }
    }
    edges.sort_by(|a, b| a.y.total_cmp(&b.y));

    let mut stems: Vec<(f32, f32)> = Vec::new();
    for (i, bottom) in edges.iter().enumerate().filter(|(_, e)| !e.top) {
        let top = edges[i + 1..]
            .iter()
            .find(|t| t.top && t.y > bottom.y && t.left < bottom.right && bottom.left < t.right);
        if let Some(top) = top
            && top.y - bottom.y <= thickest
            && stems.len() < MAX_STEMS
            && stems.last().is_none_or(|&(_, end)| bottom.y >= end)
        {
            stems.push((bottom.y, top.y));
        }
    }
    stems
}
