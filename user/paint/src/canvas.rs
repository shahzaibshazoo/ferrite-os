//! Dirty-rect pixel canvas engine, drawing tools, selection buffer,
//! bounded-memory patch undo/redo, and incremental viewport rasterizer.

use alloc::collections::VecDeque;
use alloc::vec;
use alloc::vec::Vec;
use fe_font::{FontSet, GlyphCache, LayoutOptions, MaskTarget, TextStyle, layout_text};
use fe_image::{Image, premultiply, unpremultiply};

/// Maximum canvas side in pixels.
pub const MAX_CANVAS_SIDE: u32 = 8192;
/// Maximum total pixels per canvas (32 Mpx = 128 MiB RGBA).
pub const MAX_CANVAS_PIXELS: usize = 33_554_432;
/// Default undo/redo memory budget (32 MiB).
pub const DEFAULT_HISTORY_BUDGET: usize = 32 * 1024 * 1024;

/// Integer pixel rectangle with inclusive origin `(x, y)` and size `(w, h)`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RectI {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl RectI {
    /// Creates a new integer rectangle.
    pub const fn new(x: i32, y: i32, w: i32, h: i32) -> Self {
        Self { x, y, w, h }
    }

    /// Creates a normalized positive-size rectangle from two corner points (inclusive).
    pub fn from_corners(x0: i32, y0: i32, x1: i32, y1: i32) -> Self {
        let min_x = x0.min(x1);
        let min_y = y0.min(y1);
        let max_x = x0.max(x1);
        let max_y = y0.max(y1);
        Self {
            x: min_x,
            y: min_y,
            w: max_x.saturating_sub(min_x).saturating_add(1),
            h: max_y.saturating_sub(min_y).saturating_add(1),
        }
    }

    /// Returns true if width or height is non-positive.
    pub const fn is_empty(self) -> bool {
        self.w <= 0 || self.h <= 0
    }

    /// Right edge (exclusive).
    pub const fn right(self) -> i32 {
        self.x.saturating_add(self.w)
    }

    /// Bottom edge (exclusive).
    pub const fn bottom(self) -> i32 {
        self.y.saturating_add(self.h)
    }

    /// Clamps this rectangle to `[0, width) x [0, height)`.
    pub fn clamp_to(self, width: u32, height: u32) -> Self {
        let x0 = self.x.max(0).min(width as i32);
        let y0 = self.y.max(0).min(height as i32);
        let x1 = self.right().max(x0).min(width as i32);
        let y1 = self.bottom().max(y0).min(height as i32);
        Self::new(x0, y0, x1 - x0, y1 - y0)
    }

    /// Returns the smallest rectangle enclosing `self` and `other`.
    pub fn union(self, other: Self) -> Self {
        if self.is_empty() {
            return other;
        }
        if other.is_empty() {
            return self;
        }
        let x0 = self.x.min(other.x);
        let y0 = self.y.min(other.y);
        let x1 = self.right().max(other.right());
        let y1 = self.bottom().max(other.bottom());
        Self::new(x0, y0, x1 - x0, y1 - y0)
    }

    /// Returns the intersection of `self` and `other`.
    pub fn intersect(self, other: Self) -> Self {
        if self.is_empty() || other.is_empty() {
            return Self::default();
        }
        let x0 = self.x.max(other.x);
        let y0 = self.y.max(other.y);
        let x1 = self.right().min(other.right());
        let y1 = self.bottom().min(other.bottom());
        if x1 <= x0 || y1 <= y0 {
            Self::default()
        } else {
            Self::new(x0, y0, x1 - x0, y1 - y0)
        }
    }

    /// Returns true if `(px, py)` lies inside this rectangle.
    pub const fn contains(self, px: i32, py: i32) -> bool {
        !self.is_empty() && px >= self.x && px < self.right() && py >= self.y && py < self.bottom()
    }

    /// Expands this rectangle on every side by `pad`.
    pub fn inflate(self, pad: i32) -> Self {
        if self.is_empty() {
            return self;
        }
        Self::new(
            self.x.saturating_sub(pad),
            self.y.saturating_sub(pad),
            self.w.saturating_add(pad.saturating_mul(2)),
            self.h.saturating_add(pad.saturating_mul(2)),
        )
    }
}

/// Active paint tool.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
    Pencil,
    Brush,
    Eraser,
    Bucket,
    Line,
    Rectangle,
    RoundedRect,
    Ellipse,
    Polygon,
    Text,
    Picker,
    Select,
}

impl Tool {
    /// All 12 tools in toolbar rail order.
    pub const ALL: [Tool; 12] = [
        Tool::Pencil,
        Tool::Brush,
        Tool::Eraser,
        Tool::Bucket,
        Tool::Line,
        Tool::Rectangle,
        Tool::RoundedRect,
        Tool::Ellipse,
        Tool::Polygon,
        Tool::Text,
        Tool::Picker,
        Tool::Select,
    ];

    /// Human-readable tool name.
    pub const fn label(self) -> &'static str {
        match self {
            Tool::Pencil => "Pencil",
            Tool::Brush => "Brush",
            Tool::Eraser => "Eraser",
            Tool::Bucket => "Fill",
            Tool::Line => "Line",
            Tool::Rectangle => "Rectangle",
            Tool::RoundedRect => "Rounded Rect",
            Tool::Ellipse => "Ellipse",
            Tool::Polygon => "Polygon",
            Tool::Text => "Text",
            Tool::Picker => "Color Picker",
            Tool::Select => "Select",
        }
    }

    /// Single-key keyboard shortcut hint.
    pub const fn shortcut_hint(self) -> &'static str {
        match self {
            Tool::Pencil => "P",
            Tool::Brush => "B",
            Tool::Eraser => "E",
            Tool::Bucket => "G",
            Tool::Line => "L",
            Tool::Rectangle => "U",
            Tool::RoundedRect => "D",
            Tool::Ellipse => "O",
            Tool::Polygon => "Y",
            Tool::Text => "T",
            Tool::Picker => "I",
            Tool::Select => "M",
        }
    }
}

/// Fill and outline mode for geometric shape tools.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShapeMode {
    Outline,
    Filled,
    Both,
}

impl ShapeMode {
    /// Index for segmented control widgets.
    pub const fn index(self) -> usize {
        match self {
            ShapeMode::Outline => 0,
            ShapeMode::Filled => 1,
            ShapeMode::Both => 2,
        }
    }

    /// Converts from segmented control index.
    pub const fn from_index(i: usize) -> Self {
        match i {
            1 => ShapeMode::Filled,
            2 => ShapeMode::Both,
            _ => ShapeMode::Outline,
        }
    }
}

/// Canvas resize anchor placement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Anchor {
    TopLeft,
    TopCenter,
    TopRight,
    CenterLeft,
    Center,
    CenterRight,
    BottomLeft,
    BottomCenter,
    BottomRight,
}

impl Anchor {
    /// Computes `(dx, dy)` offset for old image pixels inside the new canvas.
    pub fn offset(self, old_w: u32, old_h: u32, new_w: u32, new_h: u32) -> (i32, i32) {
        let dw = new_w as i32 - old_w as i32;
        let dh = new_h as i32 - old_h as i32;
        let x = match self {
            Anchor::TopLeft | Anchor::CenterLeft | Anchor::BottomLeft => 0,
            Anchor::TopCenter | Anchor::Center | Anchor::BottomCenter => dw / 2,
            Anchor::TopRight | Anchor::CenterRight | Anchor::BottomRight => dw,
        };
        let y = match self {
            Anchor::TopLeft | Anchor::TopCenter | Anchor::TopRight => 0,
            Anchor::CenterLeft | Anchor::Center | Anchor::CenterRight => dh / 2,
            Anchor::BottomLeft | Anchor::BottomCenter | Anchor::BottomRight => dh,
        };
        (x, y)
    }
}

/// Sampled pixel color (straight RGBA).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ColorSample {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl ColorSample {
    /// Converts to straight `0xAARRGGBB`.
    pub const fn to_straight_argb(self) -> u32 {
        ((self.a as u32) << 24) | ((self.r as u32) << 16) | ((self.g as u32) << 8) | (self.b as u32)
    }
}

/// Converts straight `0xAARRGGBB` into premultiplied `0xAARRGGBB`.
#[inline]
pub fn straight_to_premul(argb: u32) -> u32 {
    let a = ((argb >> 24) & 0xFF) as u8;
    let r = ((argb >> 16) & 0xFF) as u8;
    let g = ((argb >> 8) & 0xFF) as u8;
    let b = (argb & 0xFF) as u8;
    premultiply(r, g, b, a)
}

/// Converts premultiplied `0xAARRGGBB` into straight `0xAARRGGBB`.
#[inline]
pub fn premul_to_straight(p: u32) -> u32 {
    let [r, g, b, a] = unpremultiply(p);
    ((a as u32) << 24) | ((r as u32) << 16) | ((g as u32) << 8) | (b as u32)
}

/// Porter-Duff source-over composite of premultiplied `src` over premultiplied `dst`.
#[inline]
pub fn blend_over_premul(dst: u32, src: u32) -> u32 {
    let sa = (src >> 24) & 0xFF;
    if sa == 0 {
        return dst;
    }
    if sa == 255 {
        return src;
    }
    let inv = 255 - sa;
    let sr = (src >> 16) & 0xFF;
    let sg = (src >> 8) & 0xFF;
    let sb = src & 0xFF;

    let da = (dst >> 24) & 0xFF;
    let dr = (dst >> 16) & 0xFF;
    let dg = (dst >> 8) & 0xFF;
    let db = dst & 0xFF;

    let oa = (sa + (da * inv + 127) / 255).min(255);
    let or = (sr + (dr * inv + 127) / 255).min(255);
    let og = (sg + (dg * inv + 127) / 255).min(255);
    let ob = (sb + (db * inv + 127) / 255).min(255);
    (oa << 24) | (or << 16) | (og << 8) | ob
}

/// Scales a premultiplied color's alpha and RGB by an 8-bit coverage `cov` (`0..=255`).
#[inline]
pub fn scale_premul_coverage(premul: u32, cov: u8) -> u32 {
    if cov == 0 {
        return 0;
    }
    if cov == 255 {
        return premul;
    }
    let c = cov as u32;
    let a = (((premul >> 24) & 0xFF) * c + 127) / 255;
    let r = (((premul >> 16) & 0xFF) * c + 127) / 255;
    let g = (((premul >> 8) & 0xFF) * c + 127) / 255;
    let b = ((premul & 0xFF) * c + 127) / 255;
    (a << 24) | (r << 16) | (g << 8) | b
}

/// Pure-Rust square root for `no_std` (Newton-Raphson, exact to f32 precision).
#[inline]
pub fn sqrt_f32(x: f32) -> f32 {
    if x <= 0.0 || !x.is_finite() {
        return 0.0;
    }
    let mut y = f32::from_bits((x.to_bits() >> 1) + 0x1FC0_0000);
    for _ in 0..4 {
        y = 0.5 * (y + x / y);
    }
    y
}

/// Pure-Rust floor for `no_std`.
#[inline]
pub fn floor_f32(x: f32) -> i32 {
    let i = x as i32;
    if (i as f32) > x { i - 1 } else { i }
}

/// Pure-Rust round-to-nearest for `no_std`.
#[inline]
pub fn round_f32(x: f32) -> i32 {
    if x >= 0.0 {
        (x + 0.5) as i32
    } else {
        (x - 0.5) as i32
    }
}

/// Copied pixel selection stored in the paint internal clipboard.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SelectionClipboard {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u32>,
}

/// Active rectangular selection, optionally lifted off the canvas as a floating layer.
#[derive(Clone, Debug)]
pub struct ActiveSelection {
    /// Current bounding rectangle in canvas coordinates.
    pub rect: RectI,
    /// Floating pixels (premultiplied `0xAARRGGBB`) once lifted or pasted; `None` for marquee-only.
    pub floating: Option<Vec<u32>>,
    /// Deferred original canvas hole `(rect, fill_premul)` cleared atomically on commit.
    pub source_hole: Option<(RectI, u32)>,
}

/// Snapshot of a single undoable/redoable edit.
#[derive(Clone, Debug)]
enum HistoryEntry {
    /// Only the changed bounding rectangle is stored (tiny memory footprint for strokes).
    Patch {
        rect: RectI,
        before: Vec<u32>,
        after: Vec<u32>,
    },
    /// Full canvas replacement for resize, rotate, or crop.
    Whole {
        before_w: u32,
        before_h: u32,
        before: Vec<u32>,
        after_w: u32,
        after_h: u32,
        after: Vec<u32>,
    },
}

impl HistoryEntry {
    fn byte_size(&self) -> usize {
        match self {
            HistoryEntry::Patch { before, after, .. } => {
                (before.len() + after.len()) * core::mem::size_of::<u32>() + 64
            }
            HistoryEntry::Whole { before, after, .. } => {
                (before.len() + after.len()) * core::mem::size_of::<u32>() + 64
            }
        }
    }
}

/// Summary of undo/redo stack state and memory usage.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HistoryStats {
    pub undo_len: usize,
    pub redo_len: usize,
    pub bytes_used: usize,
    pub budget_bytes: usize,
}

/// Bounded-memory undo/redo stack storing compact rectangular pixel patches.
#[derive(Clone, Debug)]
pub struct History {
    undo: VecDeque<HistoryEntry>,
    redo: Vec<HistoryEntry>,
    bytes_used: usize,
    budget_bytes: usize,
}

impl History {
    /// Creates a new history stack capped at `budget_bytes`.
    pub fn new(budget_bytes: usize) -> Self {
        Self {
            undo: VecDeque::new(),
            redo: Vec::new(),
            bytes_used: 0,
            budget_bytes: budget_bytes.max(1024),
        }
    }

    /// Clears all undo and redo entries.
    pub fn clear(&mut self) {
        self.undo.clear();
        self.redo.clear();
        self.bytes_used = 0;
    }

    /// Returns current stack counts and memory footprint.
    pub fn stats(&self) -> HistoryStats {
        HistoryStats {
            undo_len: self.undo.len(),
            redo_len: self.redo.len(),
            bytes_used: self.bytes_used,
            budget_bytes: self.budget_bytes,
        }
    }

    /// Returns true if an undo step is available.
    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    /// Returns true if a redo step is available.
    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    fn push(&mut self, entry: HistoryEntry) {
        // Clear redo branch and reclaim its bytes.
        for r in self.redo.drain(..) {
            self.bytes_used = self.bytes_used.saturating_sub(r.byte_size());
        }
        let sz = entry.byte_size();
        // Evict oldest undo entries until within budget. Always keep at least one undo step
        // for a single large operation (such as crop/resize) up to 64 MiB so destructive
        // transforms remain undoable even under a tight multi-step budget.
        while !self.undo.is_empty() && self.bytes_used.saturating_add(sz) > self.budget_bytes {
            if let Some(old) = self.undo.pop_front() {
                self.bytes_used = self.bytes_used.saturating_sub(old.byte_size());
            }
        }
        const MAX_SINGLE_ENTRY_BYTES: usize = 64 * 1024 * 1024;
        if sz <= self.budget_bytes || (self.undo.is_empty() && sz <= MAX_SINGLE_ENTRY_BYTES) {
            self.bytes_used = self.bytes_used.saturating_add(sz);
            self.undo.push_back(entry);
        }
    }
}

/// Pending patch transaction for live multi-segment brush strokes.
#[derive(Clone, Debug)]
struct StrokePatch {
    /// Dimensions this patch was created for (guards against out-of-bounds indexing if resized).
    width: u32,
    height: u32,
    /// Tile-backed snapshots (64x64 tiles), trimmed to exact dirty bounding box on commit.
    tiles_x: usize,
    tiles: Vec<Option<Vec<u32>>>,
    touched: RectI,
}

const TILE_SIZE: usize = 64;

impl StrokePatch {
    fn new(width: u32, height: u32) -> Self {
        let tx = (width as usize).div_ceil(TILE_SIZE).max(1);
        let ty = (height as usize).div_ceil(TILE_SIZE).max(1);
        Self {
            width,
            height,
            tiles_x: tx,
            tiles: vec![None; tx * ty],
            touched: RectI::default(),
        }
    }

    fn snapshot_before_rect(&mut self, canvas: &PaintCanvas, rect: RectI) {
        if canvas.width != self.width || canvas.height != self.height {
            return;
        }
        let r = rect.clamp_to(canvas.width, canvas.height);
        if r.is_empty() {
            return;
        }
        self.touched = self.touched.union(r);
        let tx0 = (r.x as usize) / TILE_SIZE;
        let ty0 = (r.y as usize) / TILE_SIZE;
        let tx1 = ((r.right() - 1) as usize) / TILE_SIZE;
        let ty1 = ((r.bottom() - 1) as usize) / TILE_SIZE;
        for ty in ty0..=ty1 {
            for tx in tx0..=tx1 {
                let idx = ty * self.tiles_x + tx;
                if idx >= self.tiles.len() {
                    continue;
                }
                if self.tiles[idx].is_none() {
                    let bx = (tx * TILE_SIZE) as i32;
                    let by = (ty * TILE_SIZE) as i32;
                    let bw = ((canvas.width as i32) - bx).min(TILE_SIZE as i32);
                    let bh = ((canvas.height as i32) - by).min(TILE_SIZE as i32);
                    let mut buf = Vec::with_capacity((bw * bh) as usize);
                    for row in 0..bh {
                        let start = ((by + row) as usize) * (canvas.width as usize) + (bx as usize);
                        buf.extend_from_slice(&canvas.pixels[start..start + bw as usize]);
                    }
                    self.tiles[idx] = Some(buf);
                }
            }
        }
    }

    fn into_history_entry(self, canvas: &PaintCanvas) -> Option<HistoryEntry> {
        if canvas.width != self.width || canvas.height != self.height {
            return None;
        }
        let r = self.touched.clamp_to(canvas.width, canvas.height);
        if r.is_empty() {
            return None;
        }
        let n = (r.w as usize) * (r.h as usize);
        let mut before = Vec::with_capacity(n);
        let mut after = Vec::with_capacity(n);
        let mut changed = false;

        for y in r.y..r.bottom() {
            let ty = (y as usize) / TILE_SIZE;
            let row_off = (y as usize) * (canvas.width as usize);
            for x in r.x..r.right() {
                let tx = (x as usize) / TILE_SIZE;
                let tile_idx = ty * self.tiles_x + tx;
                let a = canvas.pixels[row_off + x as usize];
                let b = if let Some(tile) = &self.tiles[tile_idx] {
                    let bx = tx * TILE_SIZE;
                    let by = ty * TILE_SIZE;
                    let bw = (canvas.width as usize - bx).min(TILE_SIZE);
                    tile[(y as usize - by) * bw + (x as usize - bx)]
                } else {
                    a
                };
                if a != b {
                    changed = true;
                }
                before.push(b);
                after.push(a);
            }
        }
        if !changed {
            return None;
        }
        Some(HistoryEntry::Patch {
            rect: r,
            before,
            after,
        })
    }
}

/// Core raster canvas with dirty-rect tracking and bounded-memory patch undo/redo.
pub struct PaintCanvas {
    width: u32,
    height: u32,
    pixels: Vec<u32>,
    dirty: RectI,
    generation: u64,
    history: History,
    active_stroke: Option<StrokePatch>,
    /// Counts how many pixels were processed by the most recent edit (telemetry / test verification).
    last_processed_rect: RectI,
}

impl PaintCanvas {
    /// Creates a new canvas filled with `bg_premul` (`0` for transparent).
    pub fn new(width: u32, height: u32, bg_premul: u32, history_budget: usize) -> Self {
        let w = width.clamp(1, MAX_CANVAS_SIDE);
        let h = height.clamp(1, MAX_CANVAS_SIDE);
        let total = (w as usize)
            .saturating_mul(h as usize)
            .min(MAX_CANVAS_PIXELS);
        let h = (total / (w as usize)).max(1) as u32;
        Self {
            width: w,
            height: h,
            pixels: vec![bg_premul; (w as usize) * (h as usize)],
            dirty: RectI::new(0, 0, w as i32, h as i32),
            generation: 1,
            history: History::new(history_budget),
            active_stroke: None,
            last_processed_rect: RectI::new(0, 0, w as i32, h as i32),
        }
    }

    /// Creates a canvas initialized from an existing [`fe_image::Image`].
    pub fn from_image(img: Image, history_budget: usize) -> Result<Self, &'static str> {
        if img.width == 0 || img.height == 0 {
            return Err("Image has zero width or height.");
        }
        if img.width > MAX_CANVAS_SIDE || img.height > MAX_CANVAS_SIDE {
            return Err("Image dimensions exceed maximum canvas size (8192 px).");
        }
        let expected = (img.width as usize)
            .checked_mul(img.height as usize)
            .ok_or("Image dimensions overflow.")?;
        if expected > MAX_CANVAS_PIXELS || img.pixels.len() != expected {
            return Err("Image exceeds maximum pixel limit (32 megapixels).");
        }
        Ok(Self {
            width: img.width,
            height: img.height,
            pixels: img.pixels,
            dirty: RectI::new(0, 0, img.width as i32, img.height as i32),
            generation: 1,
            history: History::new(history_budget),
            active_stroke: None,
            last_processed_rect: RectI::new(0, 0, img.width as i32, img.height as i32),
        })
    }

    /// Canvas width in pixels.
    pub const fn width(&self) -> u32 {
        self.width
    }

    /// Canvas height in pixels.
    pub const fn height(&self) -> u32 {
        self.height
    }

    /// Raw premultiplied `0xAARRGGBB` pixel buffer.
    pub fn pixels(&self) -> &[u32] {
        &self.pixels
    }

    /// Monotonic edit generation counter.
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    /// Returns the bounding box modified by the most recent edit operation.
    pub const fn last_processed_rect(&self) -> RectI {
        self.last_processed_rect
    }

    /// Takes and clears the pending dirty rectangle.
    pub fn take_dirty(&mut self) -> RectI {
        let d = self.dirty;
        self.dirty = RectI::default();
        d
    }

    /// Returns the current pending dirty rectangle without clearing it.
    pub const fn dirty_rect(&self) -> RectI {
        self.dirty
    }

    /// Undo/redo statistics.
    pub fn history_stats(&self) -> HistoryStats {
        self.history.stats()
    }

    /// Returns true when undo is available.
    pub fn can_undo(&self) -> bool {
        self.history.can_undo()
    }

    /// Returns true when redo is available.
    pub fn can_redo(&self) -> bool {
        self.history.can_redo()
    }

    /// Exports the canvas as an [`Image`] (cloning the pixel buffer).
    pub fn to_image(&self) -> Image {
        Image {
            width: self.width,
            height: self.height,
            pixels: self.pixels.clone(),
        }
    }

    /// Returns the raw premultiplied pixel at `(x, y)`, or `None` if out of bounds.
    pub fn get_pixel(&self, x: i32, y: i32) -> Option<u32> {
        if x < 0 || y < 0 || x >= self.width as i32 || y >= self.height as i32 {
            return None;
        }
        Some(self.pixels[(y as usize) * (self.width as usize) + (x as usize)])
    }

    /// Samples straight RGBA at `(x, y)`.
    pub fn sample_color(&self, x: i32, y: i32) -> Option<ColorSample> {
        let p = self.get_pixel(x, y)?;
        let [r, g, b, a] = unpremultiply(p);
        Some(ColorSample { r, g, b, a })
    }

    /// Begins a multi-segment interactive stroke using lazy 64x64 tile snapshots.
    pub fn begin_stroke(&mut self) {
        if self.active_stroke.is_none() {
            self.active_stroke = Some(StrokePatch::new(self.width, self.height));
        }
    }

    /// Commits an interactive stroke into a single compact dirty-rect history patch.
    pub fn end_stroke(&mut self) -> bool {
        if let Some(stroke) = self.active_stroke.take()
            && let Some(entry) = stroke.into_history_entry(self)
        {
            self.history.push(entry);
            return true;
        }
        false
    }

    fn snapshot_before(&mut self, rect: RectI) {
        let r = rect.clamp_to(self.width, self.height);
        if r.is_empty() {
            return;
        }
        if let Some(mut stroke) = self.active_stroke.take() {
            stroke.snapshot_before_rect(self, r);
            self.active_stroke = Some(stroke);
        }
    }

    fn mark_dirty(&mut self, rect: RectI) {
        let r = rect.clamp_to(self.width, self.height);
        if !r.is_empty() {
            self.dirty = self.dirty.union(r);
            self.last_processed_rect = r;
            self.generation = self.generation.wrapping_add(1);
        }
    }

    fn read_rect(&self, r: RectI) -> Vec<u32> {
        let r = r.clamp_to(self.width, self.height);
        let mut out = Vec::with_capacity((r.w as usize) * (r.h as usize));
        for y in r.y..r.bottom() {
            let start = (y as usize) * (self.width as usize) + (r.x as usize);
            out.extend_from_slice(&self.pixels[start..start + r.w as usize]);
        }
        out
    }

    fn write_rect(&mut self, r: RectI, src: &[u32]) {
        let r = r.clamp_to(self.width, self.height);
        if r.is_empty() {
            return;
        }
        let rw = r.w as usize;
        for row in 0..(r.h as usize) {
            let dst_start = ((r.y as usize) + row) * (self.width as usize) + (r.x as usize);
            let src_start = row * rw;
            if src_start + rw <= src.len() {
                self.pixels[dst_start..dst_start + rw]
                    .copy_from_slice(&src[src_start..src_start + rw]);
            }
        }
        self.mark_dirty(r);
    }

    /// Executes an atomic single-region edit with automatic patch history recording.
    fn edit_region<F>(&mut self, region: RectI, f: F) -> RectI
    where
        F: FnOnce(&mut Self),
    {
        let r = region.clamp_to(self.width, self.height);
        if r.is_empty() {
            return RectI::default();
        }
        let standalone = self.active_stroke.is_none();
        let before = if standalone {
            Some(self.read_rect(r))
        } else {
            self.snapshot_before(r);
            None
        };
        f(self);
        self.mark_dirty(r);
        if let Some(before_px) = before {
            let after_px = self.read_rect(r);
            if before_px != after_px {
                self.history.push(HistoryEntry::Patch {
                    rect: r,
                    before: before_px,
                    after: after_px,
                });
            }
        }
        r
    }

    /// Draws a hard-edged pencil segment from `(x0, y0)` to `(x1, y1)`.
    pub fn draw_pencil_segment(
        &mut self,
        x0: i32,
        y0: i32,
        x1: i32,
        y1: i32,
        size: u32,
        straight_argb: u32,
    ) -> RectI {
        let size = size.clamp(1, 64) as i32;
        let rad = size / 2;
        let pad = rad + 1;
        let bbox = RectI::from_corners(x0, y0, x1, y1).inflate(pad);
        let src = straight_to_premul(straight_argb);

        self.edit_region(bbox, |c| {
            let mut x = x0;
            let mut y = y0;
            let dx = (x1 - x0).abs();
            let dy = -(y1 - y0).abs();
            let sx = if x0 < x1 { 1 } else { -1 };
            let sy = if y0 < y1 { 1 } else { -1 };
            let mut err = dx + dy;
            loop {
                c.stamp_hard_disc(x, y, size, src);
                if x == x1 && y == y1 {
                    break;
                }
                let e2 = err * 2;
                if e2 >= dy {
                    err += dy;
                    x += sx;
                }
                if e2 <= dx {
                    err += dx;
                    y += sy;
                }
            }
        })
    }

    fn stamp_hard_disc(&mut self, cx: i32, cy: i32, diameter: i32, src_premul: u32) {
        if diameter <= 1 {
            self.blend_at(cx, cy, src_premul);
            return;
        }
        let r = diameter as f32 * 0.5;
        let r2 = r * r;
        let half = (diameter + 1) / 2;
        let w = self.width as i32;
        let h = self.height as i32;
        let y0 = (cy - half).max(0);
        let y1 = (cy + half).min(h - 1);
        let x0 = (cx - half).max(0);
        let x1 = (cx + half).min(w - 1);
        for py in y0..=y1 {
            let dy = (py - cy) as f32;
            let row = (py as usize) * (self.width as usize);
            for px in x0..=x1 {
                let dx = (px - cx) as f32;
                if dx * dx + dy * dy <= r2 {
                    let idx = row + px as usize;
                    self.pixels[idx] = blend_over_premul(self.pixels[idx], src_premul);
                }
            }
        }
    }

    /// Draws a soft-edged anti-aliased brush segment from `(x0, y0)` to `(x1, y1)`.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_brush_segment(
        &mut self,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        size: u32,
        softness: f32,
        straight_argb: u32,
    ) -> RectI {
        let radius = (size.clamp(1, 64) as f32) * 0.5;
        let soft = softness.clamp(0.0, 1.0);
        let pad = (radius as i32) + 2;
        let bbox = RectI::from_corners(round_f32(x0), round_f32(y0), round_f32(x1), round_f32(y1))
            .inflate(pad);
        let src = straight_to_premul(straight_argb);

        self.edit_region(bbox, |c| {
            let dx = x1 - x0;
            let dy = y1 - y0;
            let dist = sqrt_f32(dx * dx + dy * dy);
            let step = (radius * 0.3).max(0.75);
            let steps = if dist < 1e-4 {
                0
            } else {
                ((dist / step) as i32).max(1)
            };
            for i in 0..=steps {
                let t = if steps == 0 {
                    0.0
                } else {
                    (i as f32) / (steps as f32)
                };
                c.stamp_soft_disc(x0 + dx * t, y0 + dy * t, radius, soft, src, false, 0);
            }
        })
    }

    /// Draws an eraser segment (clears alpha in transparent mode, or paints `bg_argb` in opaque mode).
    #[allow(clippy::too_many_arguments)]
    pub fn draw_eraser_segment(
        &mut self,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        size: u32,
        softness: f32,
        transparent_bg: bool,
        bg_straight_argb: u32,
    ) -> RectI {
        let radius = (size.clamp(1, 64) as f32) * 0.5;
        let soft = softness.clamp(0.0, 1.0);
        let pad = (radius as i32) + 2;
        let bbox = RectI::from_corners(round_f32(x0), round_f32(y0), round_f32(x1), round_f32(y1))
            .inflate(pad);
        let bg_premul = straight_to_premul(bg_straight_argb | 0xFF00_0000);

        self.edit_region(bbox, |c| {
            let dx = x1 - x0;
            let dy = y1 - y0;
            let dist = sqrt_f32(dx * dx + dy * dy);
            let step = (radius * 0.3).max(0.75);
            let steps = if dist < 1e-4 {
                0
            } else {
                ((dist / step) as i32).max(1)
            };
            for i in 0..=steps {
                let t = if steps == 0 {
                    0.0
                } else {
                    (i as f32) / (steps as f32)
                };
                c.stamp_soft_disc(
                    x0 + dx * t,
                    y0 + dy * t,
                    radius,
                    soft,
                    bg_premul,
                    transparent_bg,
                    bg_premul,
                );
            }
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn stamp_soft_disc(
        &mut self,
        cx: f32,
        cy: f32,
        radius: f32,
        softness: f32,
        src_premul: u32,
        erase_alpha: bool,
        _bg_premul: u32,
    ) {
        let r_outer = radius.max(0.5);
        let r_inner = r_outer * (1.0 - softness * 0.92);
        let span = (r_outer - r_inner).max(0.5);
        let x0 = floor_f32(cx - r_outer - 1.0).max(0);
        let y0 = floor_f32(cy - r_outer - 1.0).max(0);
        let x1 = (round_f32(cx + r_outer + 1.0)).min(self.width as i32 - 1);
        let y1 = (round_f32(cy + r_outer + 1.0)).min(self.height as i32 - 1);

        for py in y0..=y1 {
            let dy = (py as f32 + 0.5) - cy;
            let row = (py as usize) * (self.width as usize);
            for px in x0..=x1 {
                let dx = (px as f32 + 0.5) - cx;
                let d = sqrt_f32(dx * dx + dy * dy);
                if d >= r_outer {
                    continue;
                }
                let cov_f = if d <= r_inner {
                    1.0
                } else {
                    let u = ((r_outer - d) / span).clamp(0.0, 1.0);
                    u * u * (3.0 - 2.0 * u)
                };
                let cov = (cov_f * 255.0 + 0.5) as u8;
                if cov == 0 {
                    continue;
                }
                let idx = row + px as usize;
                if erase_alpha {
                    let keep = 255u32.saturating_sub(cov as u32);
                    let dst = self.pixels[idx];
                    let a = (((dst >> 24) & 0xFF) * keep + 127) / 255;
                    let r = (((dst >> 16) & 0xFF) * keep + 127) / 255;
                    let g = (((dst >> 8) & 0xFF) * keep + 127) / 255;
                    let b = ((dst & 0xFF) * keep + 127) / 255;
                    self.pixels[idx] = (a << 24) | (r << 16) | (g << 8) | b;
                } else {
                    let scaled = scale_premul_coverage(src_premul, cov);
                    self.pixels[idx] = blend_over_premul(self.pixels[idx], scaled);
                }
            }
        }
    }

    #[inline]
    fn blend_at(&mut self, x: i32, y: i32, src_premul: u32) {
        if x >= 0 && y >= 0 && x < self.width as i32 && y < self.height as i32 {
            let idx = (y as usize) * (self.width as usize) + (x as usize);
            self.pixels[idx] = blend_over_premul(self.pixels[idx], src_premul);
        }
    }

    /// Draws an anti-aliased straight line capsule with given thickness.
    pub fn draw_line(
        &mut self,
        x0: i32,
        y0: i32,
        x1: i32,
        y1: i32,
        thickness: u32,
        straight_argb: u32,
    ) -> RectI {
        let half = (thickness.clamp(1, 64) as f32) * 0.5;
        let pad = (half as i32) + 2;
        let bbox = RectI::from_corners(x0, y0, x1, y1).inflate(pad);
        let src = straight_to_premul(straight_argb);

        self.edit_region(bbox, |c| {
            c.rasterize_capsule(
                x0 as f32 + 0.5,
                y0 as f32 + 0.5,
                x1 as f32 + 0.5,
                y1 as f32 + 0.5,
                half,
                src,
            );
        })
    }

    fn rasterize_capsule(&mut self, ax: f32, ay: f32, bx: f32, by: f32, radius: f32, src: u32) {
        let r_clamp = radius.max(0.5);
        let pad = r_clamp + 1.5;
        let x0 = floor_f32(ax.min(bx) - pad).max(0);
        let y0 = floor_f32(ay.min(by) - pad).max(0);
        let x1 = round_f32(ax.max(bx) + pad).min(self.width as i32 - 1);
        let y1 = round_f32(ay.max(by) + pad).min(self.height as i32 - 1);
        let vx = bx - ax;
        let vy = by - ay;
        let len2 = vx * vx + vy * vy;

        for py in y0..=y1 {
            let row = (py as usize) * (self.width as usize);
            let pfy = py as f32 + 0.5;
            for px in x0..=x1 {
                let pfx = px as f32 + 0.5;
                let t = if len2 > 1e-6 {
                    (((pfx - ax) * vx + (pfy - ay) * vy) / len2).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let cx = ax + vx * t;
                let cy = ay + vy * t;
                let d = sqrt_f32((pfx - cx) * (pfx - cx) + (pfy - cy) * (pfy - cy));
                let cov_f = (r_clamp + 0.5 - d).clamp(0.0, 1.0);
                if cov_f > 0.0 {
                    let cov = (cov_f * 255.0 + 0.5) as u8;
                    let idx = row + px as usize;
                    self.pixels[idx] =
                        blend_over_premul(self.pixels[idx], scale_premul_coverage(src, cov));
                }
            }
        }
    }

    /// Draws a sharp rectangle with optional fill and outline.
    pub fn draw_rect(
        &mut self,
        rect: RectI,
        thickness: u32,
        stroke_argb: Option<u32>,
        fill_argb: Option<u32>,
    ) -> RectI {
        if rect.is_empty() {
            return RectI::default();
        }
        let t = thickness.clamp(1, 64) as i32;
        let stroke = stroke_argb.map(straight_to_premul);
        let fill = fill_argb.map(straight_to_premul);
        self.edit_region(rect, |c| {
            let cl = rect.clamp_to(c.width, c.height);
            for py in cl.y..cl.bottom() {
                let row = (py as usize) * (c.width as usize);
                let on_v = py < rect.y + t || py >= rect.bottom() - t;
                for px in cl.x..cl.right() {
                    let on_h = px < rect.x + t || px >= rect.right() - t;
                    let idx = row + px as usize;
                    if (on_v || on_h)
                        && let Some(s) = stroke
                    {
                        c.pixels[idx] = blend_over_premul(c.pixels[idx], s);
                    } else if let Some(f) = fill {
                        c.pixels[idx] = blend_over_premul(c.pixels[idx], f);
                    }
                }
            }
        })
    }

    /// Draws an anti-aliased rounded rectangle using an exact signed distance field.
    pub fn draw_rounded_rect(
        &mut self,
        rect: RectI,
        radius: u32,
        thickness: u32,
        stroke_argb: Option<u32>,
        fill_argb: Option<u32>,
    ) -> RectI {
        if rect.is_empty() {
            return RectI::default();
        }
        let hw = rect.w as f32 * 0.5;
        let hh = rect.h as f32 * 0.5;
        let cx = rect.x as f32 + hw;
        let cy = rect.y as f32 + hh;
        let r = (radius as f32).min(hw).min(hh).max(0.0);
        let t = thickness.clamp(1, 64) as f32;
        let stroke = stroke_argb.map(straight_to_premul);
        let fill = fill_argb.map(straight_to_premul);
        let bbox = rect.inflate(2);

        self.edit_region(bbox, |c| {
            let cl = bbox.clamp_to(c.width, c.height);
            let bx = (hw - r).max(0.0);
            let by = (hh - r).max(0.0);
            for py in cl.y..cl.bottom() {
                let row = (py as usize) * (c.width as usize);
                let qy = (py as f32 + 0.5 - cy).abs() - by;
                for px in cl.x..cl.right() {
                    let qx = (px as f32 + 0.5 - cx).abs() - bx;
                    let ox = qx.max(0.0);
                    let oy = qy.max(0.0);
                    let outside = sqrt_f32(ox * ox + oy * oy);
                    let inside = qx.max(qy).min(0.0);
                    let sdf = outside + inside - r;
                    let idx = row + px as usize;
                    if let Some(f) = fill {
                        let cov_f = (0.5 - sdf).clamp(0.0, 1.0);
                        if cov_f > 0.0 {
                            let cov = (cov_f * 255.0 + 0.5) as u8;
                            c.pixels[idx] =
                                blend_over_premul(c.pixels[idx], scale_premul_coverage(f, cov));
                        }
                    }
                    if let Some(s) = stroke {
                        let outer_cov = (0.5 - sdf).clamp(0.0, 1.0);
                        let inner_cov = (0.5 - (sdf + t)).clamp(0.0, 1.0);
                        let ring = (outer_cov - inner_cov).clamp(0.0, 1.0);
                        if ring > 0.0 {
                            let cov = (ring * 255.0 + 0.5) as u8;
                            c.pixels[idx] =
                                blend_over_premul(c.pixels[idx], scale_premul_coverage(s, cov));
                        }
                    }
                }
            }
        })
    }

    /// Draws an anti-aliased ellipse inscribed in `rect`.
    pub fn draw_ellipse(
        &mut self,
        rect: RectI,
        thickness: u32,
        stroke_argb: Option<u32>,
        fill_argb: Option<u32>,
    ) -> RectI {
        if rect.is_empty() {
            return RectI::default();
        }
        let rx = (rect.w as f32 * 0.5).max(0.5);
        let ry = (rect.h as f32 * 0.5).max(0.5);
        let cx = rect.x as f32 + rx;
        let cy = rect.y as f32 + ry;
        let t = thickness.clamp(1, 64) as f32;
        let stroke = stroke_argb.map(straight_to_premul);
        let fill = fill_argb.map(straight_to_premul);
        let bbox = rect.inflate(2);

        self.edit_region(bbox, |c| {
            let cl = bbox.clamp_to(c.width, c.height);
            let inv_rx = 1.0 / rx;
            let inv_ry = 1.0 / ry;
            for py in cl.y..cl.bottom() {
                let row = (py as usize) * (c.width as usize);
                let dy = py as f32 + 0.5 - cy;
                let ny = dy * inv_ry;
                for px in cl.x..cl.right() {
                    let dx = px as f32 + 0.5 - cx;
                    let nx = dx * inv_rx;
                    let k = sqrt_f32(nx * nx + ny * ny);
                    // Approximate Euclidean signed distance to ellipse boundary.
                    let grad =
                        sqrt_f32((nx * inv_rx) * (nx * inv_rx) + (ny * inv_ry) * (ny * inv_ry))
                            .max(1e-6);
                    let sdf = if k > 1e-6 {
                        (k - 1.0) * k / grad
                    } else {
                        -rx.min(ry)
                    };
                    let idx = row + px as usize;
                    if let Some(f) = fill {
                        let cov_f = (0.5 - sdf).clamp(0.0, 1.0);
                        if cov_f > 0.0 {
                            let cov = (cov_f * 255.0 + 0.5) as u8;
                            c.pixels[idx] =
                                blend_over_premul(c.pixels[idx], scale_premul_coverage(f, cov));
                        }
                    }
                    if let Some(s) = stroke {
                        let outer_cov = (0.5 - sdf).clamp(0.0, 1.0);
                        let inner_cov = (0.5 - (sdf + t)).clamp(0.0, 1.0);
                        let ring = (outer_cov - inner_cov).clamp(0.0, 1.0);
                        if ring > 0.0 {
                            let cov = (ring * 255.0 + 0.5) as u8;
                            c.pixels[idx] =
                                blend_over_premul(c.pixels[idx], scale_premul_coverage(s, cov));
                        }
                    }
                }
            }
        })
    }

    /// Draws a closed polygon from `points` with scanline even-odd fill and capsule outline.
    pub fn draw_polygon(
        &mut self,
        points: &[(i32, i32)],
        thickness: u32,
        stroke_argb: Option<u32>,
        fill_argb: Option<u32>,
    ) -> RectI {
        if points.len() < 2 {
            return RectI::default();
        }
        let mut min_x = points[0].0;
        let mut max_x = points[0].0;
        let mut min_y = points[0].1;
        let mut max_y = points[0].1;
        for &(x, y) in points {
            min_x = min_x.min(x);
            max_x = max_x.max(x);
            min_y = min_y.min(y);
            max_y = max_y.max(y);
        }
        let half = (thickness.clamp(1, 64) as f32) * 0.5;
        let bbox = RectI::from_corners(min_x, min_y, max_x, max_y).inflate((half as i32) + 2);
        let fill = fill_argb.map(straight_to_premul);
        let stroke = stroke_argb.map(straight_to_premul);

        self.edit_region(bbox, |c| {
            if let Some(f) = fill
                && points.len() >= 3
            {
                let cl = bbox.clamp_to(c.width, c.height);
                let mut xs: Vec<f32> = Vec::with_capacity(points.len());
                for py in cl.y..cl.bottom() {
                    let fy = py as f32 + 0.5;
                    xs.clear();
                    for i in 0..points.len() {
                        let (x0, y0) = points[i];
                        let (x1, y1) = points[(i + 1) % points.len()];
                        let fy0 = y0 as f32 + 0.5;
                        let fy1 = y1 as f32 + 0.5;
                        if (fy0 <= fy && fy1 > fy) || (fy1 <= fy && fy0 > fy) {
                            let t = (fy - fy0) / (fy1 - fy0);
                            xs.push((x0 as f32 + 0.5) + t * ((x1 - x0) as f32));
                        }
                    }
                    xs.sort_by(|a, b| a.total_cmp(b));
                    let row = (py as usize) * (c.width as usize);
                    for pair in xs.as_chunks::<2>().0 {
                        let sx = floor_f32(pair[0]).max(cl.x);
                        let ex = floor_f32(pair[1]).min(cl.right() - 1);
                        for px in sx..=ex {
                            let idx = row + px as usize;
                            c.pixels[idx] = blend_over_premul(c.pixels[idx], f);
                        }
                    }
                }
            }
            if let Some(s) = stroke {
                for i in 0..points.len() {
                    let (x0, y0) = points[i];
                    let (x1, y1) = points[(i + 1) % points.len()];
                    c.rasterize_capsule(
                        x0 as f32 + 0.5,
                        y0 as f32 + 0.5,
                        x1 as f32 + 0.5,
                        y1 as f32 + 0.5,
                        half,
                        s,
                    );
                }
            }
        })
    }

    /// Iterative scanline bucket flood fill with per-channel RGBA tolerance (`0..=128`).
    pub fn bucket_fill(
        &mut self,
        start_x: i32,
        start_y: i32,
        straight_argb: u32,
        tolerance: u8,
    ) -> RectI {
        if start_x < 0
            || start_y < 0
            || start_x >= self.width as i32
            || start_y >= self.height as i32
        {
            return RectI::default();
        }
        let w = self.width as i32;
        let h = self.height as i32;
        let fill_premul = straight_to_premul(straight_argb);
        let seed_px = self.pixels[(start_y as usize) * (self.width as usize) + (start_x as usize)];
        if seed_px == fill_premul && tolerance == 0 {
            return RectI::default();
        }
        let target = unpremultiply(seed_px);
        let tol = tolerance as i32;

        let matches = |p: u32| -> bool {
            if p == seed_px {
                return true;
            }
            if tol == 0 {
                return false;
            }
            let c = unpremultiply(p);
            (c[0] as i32 - target[0] as i32).abs() <= tol
                && (c[1] as i32 - target[1] as i32).abs() <= tol
                && (c[2] as i32 - target[2] as i32).abs() <= tol
                && (c[3] as i32 - target[3] as i32).abs() <= tol
        };

        let mut visited = vec![0u8; (self.width as usize) * (self.height as usize)];
        let mut filled_spans: Vec<(i32, i32, i32)> = Vec::new();
        let mut stack: Vec<(i32, i32)> = Vec::with_capacity(256);
        stack.push((start_x, start_y));

        let mut min_x = start_x;
        let mut max_x = start_x;
        let mut min_y = start_y;
        let mut max_y = start_y;

        while let Some((sx, sy)) = stack.pop() {
            if sy < 0 || sy >= h {
                continue;
            }
            let row = (sy as usize) * (self.width as usize);
            if visited[row + sx as usize] != 0 || !matches(self.pixels[row + sx as usize]) {
                continue;
            }
            let mut lx = sx;
            while lx > 0
                && visited[row + (lx - 1) as usize] == 0
                && matches(self.pixels[row + (lx - 1) as usize])
            {
                lx -= 1;
            }
            let mut rx = sx;
            while rx + 1 < w
                && visited[row + (rx + 1) as usize] == 0
                && matches(self.pixels[row + (rx + 1) as usize])
            {
                rx += 1;
            }
            for x in lx..=rx {
                visited[row + x as usize] = 1;
            }
            filled_spans.push((sy, lx, rx));
            min_x = min_x.min(lx);
            max_x = max_x.max(rx);
            min_y = min_y.min(sy);
            max_y = max_y.max(sy);

            for ny in [sy - 1, sy + 1] {
                if ny < 0 || ny >= h {
                    continue;
                }
                let nrow = (ny as usize) * (self.width as usize);
                let mut in_seg = false;
                for x in lx..=rx {
                    let ok =
                        visited[nrow + x as usize] == 0 && matches(self.pixels[nrow + x as usize]);
                    if ok && !in_seg {
                        stack.push((x, ny));
                        in_seg = true;
                    } else if !ok {
                        in_seg = false;
                    }
                }
            }
        }

        if filled_spans.is_empty() {
            return RectI::default();
        }
        let bbox = RectI::from_corners(min_x, min_y, max_x, max_y);
        self.edit_region(bbox, |c| {
            for (y, lx, rx) in filled_spans {
                let row = (y as usize) * (c.width as usize);
                for x in lx..=rx {
                    let idx = row + x as usize;
                    // For opaque fill, replace directly so tolerance-matched edges fill cleanly.
                    if (fill_premul >> 24) == 255 {
                        c.pixels[idx] = fill_premul;
                    } else {
                        c.pixels[idx] = blend_over_premul(c.pixels[idx], fill_premul);
                    }
                }
            }
        })
    }

    /// Stamps anti-aliased text onto the canvas at `(x, y)` using `fe-font`.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_text(
        &mut self,
        x: i32,
        y: i32,
        text: &str,
        size_px: u32,
        straight_argb: u32,
        fonts: &FontSet,
        cache: &mut GlyphCache,
    ) -> RectI {
        if text.is_empty() {
            return RectI::default();
        }
        let premul = straight_to_premul(straight_argb);
        let style = TextStyle::new(size_px.clamp(10, 96) as f32).color(premul);
        let laid = layout_text(fonts, text, style, &LayoutOptions::default());

        let started_here = self.active_stroke.is_none();
        if started_here {
            self.begin_stroke();
        }
        struct CanvasMask<'a> {
            canvas: &'a mut PaintCanvas,
            touched: RectI,
        }
        impl MaskTarget for CanvasMask<'_> {
            fn mask(
                &mut self,
                mx: i32,
                my: i32,
                mw: u32,
                mh: u32,
                stride: usize,
                coverage: &[u8],
                color: u32,
            ) {
                let glyph_rect = RectI::new(mx, my, mw as i32, mh as i32)
                    .clamp_to(self.canvas.width, self.canvas.height);
                if glyph_rect.is_empty() {
                    return;
                }
                self.canvas.snapshot_before(glyph_rect);
                self.touched = self.touched.union(glyph_rect);
                let cw = self.canvas.width as i32;
                let ch = self.canvas.height as i32;
                for row in 0..(mh as i32) {
                    let py = my + row;
                    if py < 0 || py >= ch {
                        continue;
                    }
                    let dst_row = (py as usize) * (self.canvas.width as usize);
                    let src_row = (row as usize) * stride;
                    for col in 0..(mw as i32) {
                        let px = mx + col;
                        if px < 0 || px >= cw {
                            continue;
                        }
                        let cov = coverage[src_row + col as usize];
                        if cov == 0 {
                            continue;
                        }
                        let idx = dst_row + px as usize;
                        let scaled = scale_premul_coverage(color, cov);
                        self.canvas.pixels[idx] =
                            blend_over_premul(self.canvas.pixels[idx], scaled);
                    }
                }
            }
        }
        let touched = {
            let mut target = CanvasMask {
                canvas: self,
                touched: RectI::default(),
            };
            laid.draw(fonts, cache, x as f32, y, &mut target);
            target.touched
        };
        if !touched.is_empty() {
            self.mark_dirty(touched);
        }
        if started_here {
            self.end_stroke();
        }
        touched
    }

    /// Copies pixels from `rect` into a [`SelectionClipboard`].
    pub fn copy_rect(&self, rect: RectI) -> Option<SelectionClipboard> {
        let r = rect.clamp_to(self.width, self.height);
        if r.is_empty() {
            return None;
        }
        Some(SelectionClipboard {
            width: r.w as u32,
            height: r.h as u32,
            pixels: self.read_rect(r),
        })
    }

    /// Clears `rect` to `fill_premul` (`0` for transparent).
    pub fn clear_rect(&mut self, rect: RectI, fill_premul: u32) -> RectI {
        self.edit_region(rect, |c| {
            let cl = rect.clamp_to(c.width, c.height);
            for py in cl.y..cl.bottom() {
                let row = (py as usize) * (c.width as usize);
                for px in cl.x..cl.right() {
                    c.pixels[row + px as usize] = fill_premul;
                }
            }
        })
    }

    /// Stamps floating selection pixels onto the canvas at `dest_rect` (source-over blended).
    pub fn stamp_floating(&mut self, dest: RectI, pixels: &[u32]) -> RectI {
        self.apply_selection_commit(None, dest, pixels)
    }

    /// Atomically clears an optional lifted source hole and stamps floating selection pixels at
    /// `dest` inside a single undoable history patch.
    pub fn apply_selection_commit(
        &mut self,
        source_hole: Option<(RectI, u32)>,
        dest: RectI,
        pixels: &[u32],
    ) -> RectI {
        if dest.is_empty() || pixels.len() != (dest.w as usize) * (dest.h as usize) {
            return RectI::default();
        }
        let region = match source_hole {
            Some((hole, _)) => hole.union(dest),
            None => dest,
        };
        self.edit_region(region, |c| {
            if let Some((hole, fill_premul)) = source_hole {
                let hcl = hole.clamp_to(c.width, c.height);
                for py in hcl.y..hcl.bottom() {
                    let row = (py as usize) * (c.width as usize);
                    for px in hcl.x..hcl.right() {
                        c.pixels[row + px as usize] = fill_premul;
                    }
                }
            }
            let cl = dest.clamp_to(c.width, c.height);
            for py in cl.y..cl.bottom() {
                let sy = (py - dest.y) as usize;
                let dst_row = (py as usize) * (c.width as usize);
                let src_row = sy * (dest.w as usize);
                for px in cl.x..cl.right() {
                    let sx = (px - dest.x) as usize;
                    let src = pixels[src_row + sx];
                    if src != 0 {
                        let idx = dst_row + px as usize;
                        c.pixels[idx] = blend_over_premul(c.pixels[idx], src);
                    }
                }
            }
        })
    }

    /// Replaces the entire canvas with a new width, height, and pixel buffer, recording undo.
    fn apply_whole_transform(&mut self, new_w: u32, new_h: u32, new_px: Vec<u32>) {
        // Close any active interactive stroke cleanly before changing canvas dimensions.
        self.end_stroke();
        self.active_stroke = None;
        let old_w = self.width;
        let old_h = self.height;
        let old_px = core::mem::replace(&mut self.pixels, new_px);
        self.width = new_w;
        self.height = new_h;
        let after_px = self.pixels.clone();
        self.history.push(HistoryEntry::Whole {
            before_w: old_w,
            before_h: old_h,
            before: old_px,
            after_w: new_w,
            after_h: new_h,
            after: after_px,
        });
        self.mark_dirty(RectI::new(0, 0, new_w as i32, new_h as i32));
    }

    /// Crops the canvas to `rect`.
    pub fn crop(&mut self, rect: RectI) -> bool {
        let r = rect.clamp_to(self.width, self.height);
        if r.is_empty() {
            return false;
        }
        let px = self.read_rect(r);
        self.apply_whole_transform(r.w as u32, r.h as u32, px);
        true
    }

    /// Resizes the canvas (keeping original pixels at 1:1 anchored by `anchor`).
    pub fn resize_canvas(
        &mut self,
        new_w: u32,
        new_h: u32,
        anchor: Anchor,
        fill_premul: u32,
    ) -> Result<(), &'static str> {
        let nw = new_w.clamp(1, MAX_CANVAS_SIDE);
        let nh = new_h.clamp(1, MAX_CANVAS_SIDE);
        let total = (nw as usize)
            .checked_mul(nh as usize)
            .ok_or("Canvas size overflows.")?;
        if total > MAX_CANVAS_PIXELS {
            return Err("Requested canvas size exceeds 32 megapixels.");
        }
        let (ox, oy) = anchor.offset(self.width, self.height, nw, nh);
        let mut out = vec![fill_premul; total];
        for sy in 0..(self.height as i32) {
            let dy = sy + oy;
            if dy < 0 || dy >= nh as i32 {
                continue;
            }
            let src_row = (sy as usize) * (self.width as usize);
            let dst_row = (dy as usize) * (nw as usize);
            for sx in 0..(self.width as i32) {
                let dx = sx + ox;
                if dx < 0 || dx >= nw as i32 {
                    continue;
                }
                out[dst_row + dx as usize] = self.pixels[src_row + sx as usize];
            }
        }
        self.apply_whole_transform(nw, nh, out);
        Ok(())
    }

    /// Resizes the image contents using bilinear (`smooth = true`) or nearest-neighbor resampling.
    pub fn resize_image(
        &mut self,
        new_w: u32,
        new_h: u32,
        smooth: bool,
    ) -> Result<(), &'static str> {
        let nw = new_w.clamp(1, MAX_CANVAS_SIDE);
        let nh = new_h.clamp(1, MAX_CANVAS_SIDE);
        let total = (nw as usize)
            .checked_mul(nh as usize)
            .ok_or("Image size overflows.")?;
        if total > MAX_CANVAS_PIXELS {
            return Err("Requested image size exceeds 32 megapixels.");
        }
        let ow = self.width as usize;
        let oh = self.height as usize;
        let mut out = vec![0u32; total];

        if !smooth {
            for dy in 0..(nh as usize) {
                let sy = (dy * oh / nh as usize).min(oh - 1);
                let srow = sy * ow;
                let drow = dy * (nw as usize);
                for dx in 0..(nw as usize) {
                    let sx = (dx * ow / nw as usize).min(ow - 1);
                    out[drow + dx] = self.pixels[srow + sx];
                }
            }
        } else {
            let scale_x = (ow as f32) / (nw as f32);
            let scale_y = (oh as f32) / (nh as f32);
            for dy in 0..(nh as usize) {
                let fy = ((dy as f32 + 0.5) * scale_y - 0.5).clamp(0.0, (oh - 1) as f32);
                let y0 = floor_f32(fy).max(0) as usize;
                let y1 = (y0 + 1).min(oh - 1);
                let wy = fy - y0 as f32;
                let drow = dy * (nw as usize);
                for dx in 0..(nw as usize) {
                    let fx = ((dx as f32 + 0.5) * scale_x - 0.5).clamp(0.0, (ow - 1) as f32);
                    let x0 = floor_f32(fx).max(0) as usize;
                    let x1 = (x0 + 1).min(ow - 1);
                    let wx = fx - x0 as f32;

                    let p00 = self.pixels[y0 * ow + x0];
                    let p10 = self.pixels[y0 * ow + x1];
                    let p01 = self.pixels[y1 * ow + x0];
                    let p11 = self.pixels[y1 * ow + x1];

                    let w00 = (1.0 - wx) * (1.0 - wy);
                    let w10 = wx * (1.0 - wy);
                    let w01 = (1.0 - wx) * wy;
                    let w11 = wx * wy;

                    let ch = |shift: u32| -> u32 {
                        let v = ((p00 >> shift) & 0xFF) as f32 * w00
                            + ((p10 >> shift) & 0xFF) as f32 * w10
                            + ((p01 >> shift) & 0xFF) as f32 * w01
                            + ((p11 >> shift) & 0xFF) as f32 * w11;
                        (v + 0.5).clamp(0.0, 255.0) as u32
                    };
                    out[drow + dx] = (ch(24) << 24) | (ch(16) << 16) | (ch(8) << 8) | ch(0);
                }
            }
        }
        self.apply_whole_transform(nw, nh, out);
        Ok(())
    }

    /// Rotates the canvas 90 degrees clockwise.
    pub fn rotate_90_cw(&mut self) {
        let ow = self.width as usize;
        let oh = self.height as usize;
        let nw = self.height;
        let nh = self.width;
        let mut out = vec![0u32; ow * oh];
        for y in 0..oh {
            for x in 0..ow {
                let dx = oh - 1 - y;
                let dy = x;
                out[dy * (nw as usize) + dx] = self.pixels[y * ow + x];
            }
        }
        self.apply_whole_transform(nw, nh, out);
    }

    /// Rotates the canvas 90 degrees counter-clockwise.
    pub fn rotate_90_ccw(&mut self) {
        let ow = self.width as usize;
        let oh = self.height as usize;
        let nw = self.height;
        let nh = self.width;
        let mut out = vec![0u32; ow * oh];
        for y in 0..oh {
            for x in 0..ow {
                let dx = y;
                let dy = ow - 1 - x;
                out[dy * (nw as usize) + dx] = self.pixels[y * ow + x];
            }
        }
        self.apply_whole_transform(nw, nh, out);
    }

    /// Rotates the canvas 180 degrees.
    pub fn rotate_180(&mut self) {
        let n = self.pixels.len();
        let mut out = vec![0u32; n];
        for i in 0..n {
            out[n - 1 - i] = self.pixels[i];
        }
        self.apply_whole_transform(self.width, self.height, out);
    }

    /// Flips the canvas horizontally.
    pub fn flip_horizontal(&mut self) {
        let w = self.width as usize;
        let h = self.height as usize;
        let mut out = vec![0u32; w * h];
        for y in 0..h {
            let row = y * w;
            for x in 0..w {
                out[row + (w - 1 - x)] = self.pixels[row + x];
            }
        }
        self.apply_whole_transform(self.width, self.height, out);
    }

    /// Flips the canvas vertically.
    pub fn flip_vertical(&mut self) {
        let w = self.width as usize;
        let h = self.height as usize;
        let mut out = vec![0u32; w * h];
        for y in 0..h {
            let src = y * w;
            let dst = (h - 1 - y) * w;
            out[dst..dst + w].copy_from_slice(&self.pixels[src..src + w]);
        }
        self.apply_whole_transform(self.width, self.height, out);
    }

    /// Inverts RGB colors while preserving pixel alpha.
    pub fn invert_colors(&mut self) {
        let full = RectI::new(0, 0, self.width as i32, self.height as i32);
        self.edit_region(full, |c| {
            for p in &mut c.pixels {
                let [r, g, b, a] = unpremultiply(*p);
                *p = premultiply(255 - r, 255 - g, 255 - b, a);
            }
        });
    }

    /// Undoes the most recent edit, returning true if an entry was undone.
    pub fn undo(&mut self) -> bool {
        self.end_stroke();
        self.active_stroke = None;
        let Some(entry) = self.history.undo.pop_back() else {
            return false;
        };
        match &entry {
            HistoryEntry::Patch { rect, before, .. } => {
                self.write_rect(*rect, before);
            }
            HistoryEntry::Whole {
                before_w,
                before_h,
                before,
                ..
            } => {
                self.width = *before_w;
                self.height = *before_h;
                self.pixels = before.clone();
                self.mark_dirty(RectI::new(0, 0, self.width as i32, self.height as i32));
            }
        }
        self.history.redo.push(entry);
        true
    }

    /// Redoes the most recently undone edit, returning true if an entry was redone.
    pub fn redo(&mut self) -> bool {
        self.end_stroke();
        self.active_stroke = None;
        let Some(entry) = self.history.redo.pop() else {
            return false;
        };
        match &entry {
            HistoryEntry::Patch { rect, after, .. } => {
                self.write_rect(*rect, after);
            }
            HistoryEntry::Whole {
                after_w,
                after_h,
                after,
                ..
            } => {
                self.width = *after_w;
                self.height = *after_h;
                self.pixels = after.clone();
                self.mark_dirty(RectI::new(0, 0, self.width as i32, self.height as i32));
            }
        }
        self.history.undo.push_back(entry);
        true
    }
}

/// Incremental viewport image renderer: updates only the screen sub-rectangle touched by
/// a canvas edit, renders sharp nearest-neighbor pixels when zoomed in (`>= 100%`), smooth
/// box-sampled pixels when zoomed out (`< 100%`), transparency checkerboard, and crisp 1 px
/// pixel grid at `>= 400%` zoom.
pub struct ViewportCache {
    image: Image,
    /// Last rendered parameters so pan/zoom/size changes trigger full rebuild,
    /// while in-place strokes only re-rasterize the mapped dirty rect!
    last_w: u32,
    last_h: u32,
    last_canvas_w: u32,
    last_canvas_h: u32,
    last_zoom_bits: u32,
    last_origin_x_bits: u32,
    last_origin_y_bits: u32,
    last_grid: bool,
    last_dark: bool,
    last_canvas_gen: u64,
    last_has_floating_pixels: bool,
    last_floating_rect: Option<RectI>,
    last_floating_hole: Option<(RectI, u32)>,
    /// Number of viewport pixels updated on the most recent sync (proves partial work!).
    pub last_updated_pixels: usize,
}

impl Default for ViewportCache {
    fn default() -> Self {
        Self::new()
    }
}

impl ViewportCache {
    /// Creates an empty viewport cache.
    pub fn new() -> Self {
        Self {
            image: Image {
                width: 1,
                height: 1,
                pixels: vec![0xFF00_0000],
            },
            last_w: 0,
            last_h: 0,
            last_canvas_w: 0,
            last_canvas_h: 0,
            last_zoom_bits: 0,
            last_origin_x_bits: 0,
            last_origin_y_bits: 0,
            last_grid: false,
            last_dark: false,
            last_canvas_gen: 0,
            last_has_floating_pixels: false,
            last_floating_rect: None,
            last_floating_hole: None,
            last_updated_pixels: 0,
        }
    }

    /// Forces full re-rasterization on the next sync.
    pub fn invalidate(&mut self) {
        self.last_w = 0;
    }

    /// Synchronizes the viewport bitmap for the visible canvas intersection `[dst_w x dst_h]`,
    /// where pixel `(0, 0)` of the returned image maps to canvas coordinates `(src_origin_x, src_origin_y)`.
    #[allow(clippy::too_many_arguments)]
    pub fn sync(
        &mut self,
        canvas: &mut PaintCanvas,
        dst_w: u32,
        dst_h: u32,
        zoom: f32,
        src_origin_x: f32,
        src_origin_y: f32,
        show_grid: bool,
        dark_theme: bool,
        floating: Option<&ActiveSelection>,
        force_full: bool,
    ) -> &Image {
        let dw = dst_w.max(1);
        let dh = dst_h.max(1);
        let grid_active = show_grid && zoom >= 4.0;
        let dirty = canvas.take_dirty();

        let has_floating_pixels = floating.is_some_and(|s| s.floating.is_some());
        let cur_float_rect = floating.filter(|s| s.floating.is_some()).map(|s| s.rect);
        let cur_float_hole = floating.and_then(|s| s.source_hole);
        let floating_changed = has_floating_pixels != self.last_has_floating_pixels
            || cur_float_rect != self.last_floating_rect
            || cur_float_hole != self.last_floating_hole;

        let params_changed = force_full
            || self.last_w != dw
            || self.last_h != dh
            || self.last_canvas_w != canvas.width()
            || self.last_canvas_h != canvas.height()
            || self.last_zoom_bits != zoom.to_bits()
            || self.last_origin_x_bits != src_origin_x.to_bits()
            || self.last_origin_y_bits != src_origin_y.to_bits()
            || self.last_grid != grid_active
            || self.last_dark != dark_theme
            || floating_changed;

        if self.image.width != dw || self.image.height != dh {
            self.image = Image {
                width: dw,
                height: dh,
                pixels: vec![0xFF00_0000; (dw as usize) * (dh as usize)],
            };
        }

        let update_rect = if params_changed {
            RectI::new(0, 0, dw as i32, dh as i32)
        } else if !dirty.is_empty() || self.last_canvas_gen != canvas.generation() {
            if dirty.is_empty() {
                RectI::new(0, 0, dw as i32, dh as i32)
            } else {
                // Map canvas dirty rect to viewport pixel rect with 2 px safety pad.
                let vx0 = floor_f32((dirty.x as f32 - src_origin_x) * zoom) - 2;
                let vy0 = floor_f32((dirty.y as f32 - src_origin_y) * zoom) - 2;
                let vx1 = round_f32((dirty.right() as f32 - src_origin_x) * zoom) + 2;
                let vy1 = round_f32((dirty.bottom() as f32 - src_origin_y) * zoom) + 2;
                RectI::from_corners(vx0, vy0, vx1, vy1).clamp_to(dw, dh)
            }
        } else {
            self.last_updated_pixels = 0;
            return &self.image;
        };

        self.last_w = dw;
        self.last_h = dh;
        self.last_canvas_w = canvas.width();
        self.last_canvas_h = canvas.height();
        self.last_zoom_bits = zoom.to_bits();
        self.last_origin_x_bits = src_origin_x.to_bits();
        self.last_origin_y_bits = src_origin_y.to_bits();
        self.last_grid = grid_active;
        self.last_dark = dark_theme;
        self.last_canvas_gen = canvas.generation();
        self.last_has_floating_pixels = has_floating_pixels;
        self.last_floating_rect = cur_float_rect;
        self.last_floating_hole = cur_float_hole;

        if update_rect.is_empty() {
            self.last_updated_pixels = 0;
            return &self.image;
        }

        let cw = canvas.width() as i32;
        let ch = canvas.height() as i32;
        let cw_u = canvas.width() as usize;
        let px_buf = canvas.pixels();

        let (ck_a, ck_b, grid_col) = if dark_theme {
            (0xFF2B_3038u32, 0xFF36_3C46u32, 0xFF4A_5360u32)
        } else {
            (0xFFE6_E9EEu32, 0xFFF6_F7F9u32, 0xFFB8_C0CCu32)
        };
        let inv_zoom = 1.0 / zoom.max(0.05);
        let float_ref = floating.and_then(|s| s.floating.as_deref().map(|f| (s.rect, f)));
        let hole_ref = floating.and_then(|s| s.source_hole);

        for vy in update_rect.y..update_rect.bottom() {
            let cy_f = src_origin_y + (vy as f32 + 0.5) * inv_zoom;
            let cy = floor_f32(cy_f).clamp(0, ch - 1);
            let on_h_grid = grid_active && {
                let prev_cy = floor_f32(src_origin_y + (vy as f32 - 0.5) * inv_zoom);
                vy > 0 && cy != prev_cy
            };
            let dst_row = (vy as usize) * (dw as usize);
            let src_row = (cy as usize) * cw_u;
            let ck_row = (vy >> 3) & 1;

            for vx in update_rect.x..update_rect.right() {
                let cx_f = src_origin_x + (vx as f32 + 0.5) * inv_zoom;
                let cx = floor_f32(cx_f).clamp(0, cw - 1);
                let on_v_grid = grid_active && {
                    let prev_cx = floor_f32(src_origin_x + (vx as f32 - 0.5) * inv_zoom);
                    vx > 0 && cx != prev_cx
                };

                let mut src_px = px_buf[src_row + cx as usize];
                if let Some((hrect, hfill)) = hole_ref
                    && hrect.contains(cx, cy)
                {
                    src_px = hfill;
                }
                if let Some((frect, fpx)) = float_ref
                    && frect.contains(cx, cy)
                {
                    let fx = (cx - frect.x) as usize;
                    let fy = (cy - frect.y) as usize;
                    let fp = fpx[fy * (frect.w as usize) + fx];
                    if fp != 0 {
                        src_px = blend_over_premul(src_px, fp);
                    }
                }

                let bg = if ((vx >> 3) & 1) == ck_row {
                    ck_a
                } else {
                    ck_b
                };
                let mut out_px = if (src_px >> 24) == 255 {
                    src_px
                } else {
                    blend_over_premul(bg, src_px)
                };
                if on_h_grid || on_v_grid {
                    // Subtle 50% grid blend so bright and dark pixels stay legible.
                    out_px = blend_over_premul(out_px, scale_premul_coverage(grid_col, 110));
                }
                self.image.pixels[dst_row + vx as usize] = out_px;
            }
        }
        self.last_updated_pixels = (update_rect.w as usize) * (update_rect.h as usize);
        &self.image
    }
}
