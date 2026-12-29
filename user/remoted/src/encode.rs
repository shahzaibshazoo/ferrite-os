//! Framebuffer damage coalescing, cheap CopyRect detection, RFB encoders
//! (Raw, CopyRect, Hextile, Zlib, ZRLE), and pseudo-encodings (Cursor,
//! DesktopSize, ExtendedDesktopSize, LastRect).

use fe_display::Rect as DisplayRect;
use fe_ulib::prelude::*;

use crate::pixel::PixelFormat;
use crate::rfb::{
    ENC_COPY_RECT, ENC_HEXTILE, ENC_RAW, ENC_ZLIB, ENC_ZRLE, PSEUDO_CURSOR, PSEUDO_DESKTOP_SIZE,
    PSEUDO_EXTENDED_DESKTOP_SIZE, PSEUDO_LAST_RECT, s2c,
};
use crate::zlib::ZlibEncoder;

/// Maximum pending damage rectangles tracked per client before coalescing.
pub const MAX_DAMAGE_RECTS: usize = 32;

/// Unsigned screen rectangle in framebuffer pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DamageRect {
    /// Left pixel coordinate.
    pub x: u16,
    /// Top pixel coordinate.
    pub y: u16,
    /// Width in pixels.
    pub w: u16,
    /// Height in pixels.
    pub h: u16,
}

impl DamageRect {
    /// Construct a rectangle.
    pub const fn new(x: u16, y: u16, w: u16, h: u16) -> Self {
        Self { x, y, w, h }
    }

    /// Right exclusive X coordinate.
    #[inline]
    pub const fn right(self) -> u32 {
        self.x as u32 + self.w as u32
    }

    /// Bottom exclusive Y coordinate.
    #[inline]
    pub const fn bottom(self) -> u32 {
        self.y as u32 + self.h as u32
    }

    /// Area in pixels.
    #[inline]
    pub const fn area(self) -> u32 {
        self.w as u32 * self.h as u32
    }

    /// Clip to screen bounds `[0..fb_w, 0..fb_h]`.
    pub fn clip(self, fb_w: u16, fb_h: u16) -> Option<Self> {
        let x0 = u32::from(self.x).min(u32::from(fb_w));
        let y0 = u32::from(self.y).min(u32::from(fb_h));
        let x1 = self.right().min(u32::from(fb_w));
        let y1 = self.bottom().min(u32::from(fb_h));
        if x1 > x0 && y1 > y0 {
            Some(Self::new(
                x0 as u16,
                y0 as u16,
                (x1 - x0) as u16,
                (y1 - y0) as u16,
            ))
        } else {
            None
        }
    }

    /// Clip a signed `fe_display::Rect` to `[0..fb_w, 0..fb_h]`.
    pub fn from_display_rect(r: DisplayRect, fb_w: u16, fb_h: u16) -> Option<Self> {
        if r.w <= 0 || r.h <= 0 {
            return None;
        }
        let x0 = r.x.max(0).min(i32::from(fb_w));
        let y0 = r.y.max(0).min(i32::from(fb_h));
        let x1 = r.x.saturating_add(r.w).max(0).min(i32::from(fb_w));
        let y1 = r.y.saturating_add(r.h).max(0).min(i32::from(fb_h));
        if x1 > x0 && y1 > y0 {
            Some(Self::new(
                x0 as u16,
                y0 as u16,
                (x1 - x0) as u16,
                (y1 - y0) as u16,
            ))
        } else {
            None
        }
    }

    /// Intersection of two rectangles.
    pub fn intersect(self, other: Self) -> Option<Self> {
        let x0 = self.x.max(other.x);
        let y0 = self.y.max(other.y);
        let x1 = self.right().min(other.right());
        let y1 = self.bottom().min(other.bottom());
        if x1 > u32::from(x0) && y1 > u32::from(y0) {
            Some(Self::new(
                x0,
                y0,
                (x1 - u32::from(x0)) as u16,
                (y1 - u32::from(y0)) as u16,
            ))
        } else {
            None
        }
    }

    /// True if `self` completely contains `other`.
    #[inline]
    pub const fn contains(self, other: Self) -> bool {
        other.x >= self.x
            && other.y >= self.y
            && other.right() <= self.right()
            && other.bottom() <= self.bottom()
    }

    /// True if `self` overlaps or touches `other`.
    #[inline]
    pub const fn overlaps_or_touches(self, other: Self) -> bool {
        (self.x as u32) <= other.right()
            && (other.x as u32) <= self.right()
            && (self.y as u32) <= other.bottom()
            && (other.y as u32) <= self.bottom()
    }

    /// Smallest bounding box covering both rectangles.
    pub fn union(self, other: Self) -> Self {
        let x0 = self.x.min(other.x);
        let y0 = self.y.min(other.y);
        let x1 = self.right().max(other.right());
        let y1 = self.bottom().max(other.bottom());
        Self::new(
            x0,
            y0,
            (x1 - u32::from(x0)) as u16,
            (y1 - u32::from(y0)) as u16,
        )
    }

    /// Subtract `cut` from `self`, appending up to 4 non-overlapping remainder strips to `out`.
    pub fn subtract(self, cut: Self, out: &mut Vec<Self>) {
        let Some(inter) = self.intersect(cut) else {
            out.push(self);
            return;
        };
        // Top strip
        if inter.y > self.y {
            out.push(Self::new(self.x, self.y, self.w, inter.y - self.y));
        }
        // Bottom strip
        if inter.bottom() < self.bottom() {
            let y = inter.bottom() as u16;
            out.push(Self::new(
                self.x,
                y,
                self.w,
                (self.bottom() - inter.bottom()) as u16,
            ));
        }
        // Left strip
        if inter.x > self.x {
            out.push(Self::new(self.x, inter.y, inter.x - self.x, inter.h));
        }
        // Right strip
        if inter.right() < self.right() {
            let x = inter.right() as u16;
            out.push(Self::new(
                x,
                inter.y,
                (self.right() - inter.right()) as u16,
                inter.h,
            ));
        }
    }
}

/// Bounded damage accumulator per client that coalesces overlapping/excess rects.
#[derive(Clone, Debug, Default)]
pub struct DamageRegion {
    rects: Vec<DamageRect>,
    /// True if damage from more than one frame accumulated before being sent.
    pub coalesced_multi_frame: bool,
}

impl DamageRegion {
    /// Create an empty damage region.
    pub const fn new() -> Self {
        Self {
            rects: Vec::new(),
            coalesced_multi_frame: false,
        }
    }

    /// True when no damage is pending.
    pub fn is_empty(&self) -> bool {
        self.rects.is_empty()
    }

    /// Number of coalesced rectangles currently stored.
    pub fn len(&self) -> usize {
        self.rects.len()
    }

    /// Clear all pending damage.
    pub fn clear(&mut self) {
        self.rects.clear();
        self.coalesced_multi_frame = false;
    }

    /// Mark the entire screen dirty.
    pub fn set_full(&mut self, fb_w: u16, fb_h: u16) {
        self.rects.clear();
        if fb_w > 0 && fb_h > 0 {
            self.rects.push(DamageRect::new(0, 0, fb_w, fb_h));
        }
        self.coalesced_multi_frame = true;
    }

    /// Add one damaged rectangle, coalescing overlaps and enforcing `MAX_DAMAGE_RECTS`.
    pub fn add_rect(&mut self, rect: DamageRect, fb_w: u16, fb_h: u16) {
        let Some(mut r) = rect.clip(fb_w, fb_h) else {
            return;
        };
        if self.rects.iter().any(|existing| existing.contains(r)) {
            return;
        }
        let mut merged = true;
        while merged {
            merged = false;
            let mut i = 0;
            while i < self.rects.len() {
                let e = self.rects[i];
                if r.contains(e) {
                    self.rects.swap_remove(i);
                    continue;
                }
                if r.overlaps_or_touches(e) {
                    let u = r.union(e);
                    // Merge overlapping/adjacent rects when union doesn't bloat wildly.
                    if u.area() <= r.area() + e.area() + 4096 {
                        r = u;
                        self.rects.swap_remove(i);
                        merged = true;
                        continue;
                    }
                }
                i += 1;
            }
        }
        self.rects.push(r);
        self.compact();
    }

    fn compact(&mut self) {
        while self.rects.len() > MAX_DAMAGE_RECTS {
            // Merge the pair with minimum union area increase.
            let mut best = (0usize, 1usize, u32::MAX);
            for i in 0..self.rects.len() {
                for j in (i + 1)..self.rects.len() {
                    let a = self.rects[i];
                    let b = self.rects[j];
                    let waste = a.union(b).area().saturating_sub(a.area() + b.area());
                    if waste < best.2 {
                        best = (i, j, waste);
                    }
                }
            }
            let (i, j, _) = best;
            let merged = self.rects[i].union(self.rects[j]);
            self.rects[i] = merged;
            self.rects.swap_remove(j);
        }
    }

    /// Extract damaged rectangles clipped to `req`, removing them from pending damage.
    pub fn take_for_request(&mut self, req: DamageRect) -> Vec<DamageRect> {
        let mut out = Vec::new();
        let mut remaining = Vec::new();
        for r in self.rects.drain(..) {
            if let Some(inter) = r.intersect(req) {
                out.push(inter);
                r.subtract(req, &mut remaining);
            } else {
                remaining.push(r);
            }
        }
        self.rects = remaining;
        if self.rects.is_empty() {
            self.coalesced_multi_frame = false;
        }
        out
    }
}

/// Primary pixel encoding preference selected from client `SetEncodings`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PixelEncoding {
    /// Raw (0).
    Raw,
    /// Hextile (5).
    Hextile,
    /// Zlib (6).
    Zlib,
    /// ZRLE (16).
    Zrle,
}

/// Negotiated client encoding and pseudo-encoding capabilities.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClientEncodings {
    /// Preferred pixel encoding (first supported encoding in client list).
    pub primary: PixelEncoding,
    /// Client supports `CopyRect` (1).
    pub copy_rect: bool,
    /// Client supports `Cursor` (-239).
    pub cursor: bool,
    /// Client supports `DesktopSize` (-223).
    pub desktop_size: bool,
    /// Client supports `ExtendedDesktopSize` (-308).
    pub extended_desktop_size: bool,
    /// Client supports `LastRect` (-224).
    pub last_rect: bool,
    /// Client supports `ExtendedClipboard` (-1063131698).
    pub extended_clipboard: bool,
}

impl Default for ClientEncodings {
    fn default() -> Self {
        Self {
            primary: PixelEncoding::Raw,
            copy_rect: false,
            cursor: false,
            desktop_size: false,
            extended_desktop_size: false,
            last_rect: false,
            extended_clipboard: false,
        }
    }
}

impl ClientEncodings {
    /// Resolve capabilities from a `SetEncodings` ID list in preference order.
    pub fn from_list(ids: &[i32]) -> Self {
        let mut caps = Self::default();
        let mut primary_set = false;
        for &id in ids {
            match id {
                ENC_RAW if !primary_set => {
                    caps.primary = PixelEncoding::Raw;
                    primary_set = true;
                }
                ENC_HEXTILE if !primary_set => {
                    caps.primary = PixelEncoding::Hextile;
                    primary_set = true;
                }
                ENC_ZLIB if !primary_set => {
                    caps.primary = PixelEncoding::Zlib;
                    primary_set = true;
                }
                ENC_ZRLE if !primary_set => {
                    caps.primary = PixelEncoding::Zrle;
                    primary_set = true;
                }
                ENC_COPY_RECT => caps.copy_rect = true,
                PSEUDO_CURSOR => caps.cursor = true,
                PSEUDO_DESKTOP_SIZE => caps.desktop_size = true,
                PSEUDO_EXTENDED_DESKTOP_SIZE => caps.extended_desktop_size = true,
                PSEUDO_LAST_RECT => caps.last_rect = true,
                crate::rfb::PSEUDO_EXTENDED_CLIPBOARD => caps.extended_clipboard = true,
                _ => {}
            }
        }
        caps
    }
}

/// Cheaply detected `CopyRect` match within a damaged rectangle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CopyMatch {
    /// Destination rectangle in the current frame.
    pub dst: DamageRect,
    /// Source X coordinate in the previous frame.
    pub src_x: u16,
    /// Source Y coordinate in the previous frame.
    pub src_y: u16,
}

/// Cheaply detect a vertical scroll or 2D translation inside `rect` comparing
/// `prev_fb` against `curr_fb`.
pub fn detect_copy_rect(
    prev_fb: &[u32],
    curr_fb: &[u32],
    fb_w: u16,
    fb_h: u16,
    rect: DamageRect,
) -> Option<CopyMatch> {
    let stride = usize::from(fb_w);
    let total = stride * usize::from(fb_h);
    if prev_fb.len() < total || curr_fb.len() < total || rect.w < 32 || rect.h < 32 {
        return None;
    }

    // Phase 1: fast vertical scroll check (common in terminal/editor scrolling).
    if let Some(m) = detect_vertical_scroll(prev_fb, curr_fb, stride, rect) {
        return Some(m);
    }

    // Phase 2: cheap 2D translation check (common in window dragging).
    detect_2d_translation(prev_fb, curr_fb, fb_w, fb_h, rect)
}

fn is_non_uniform(slice: &[u32]) -> bool {
    let first = slice[0];
    slice.iter().any(|&p| p != first)
}

fn detect_vertical_scroll(
    prev_fb: &[u32],
    curr_fb: &[u32],
    stride: usize,
    rect: DamageRect,
) -> Option<CopyMatch> {
    let rx = usize::from(rect.x);
    let ry = usize::from(rect.y);
    let rw = usize::from(rect.w);
    let rh = usize::from(rect.h);
    let probe_len = 16usize.min(rw);

    // Pick a non-uniform probe strip near the middle of the rect.
    let mut chosen = None;
    for frac_y in [rh / 2, rh / 3, (rh * 2) / 3, rh / 4, (rh * 3) / 4] {
        let py = ry + frac_y;
        for frac_x in [0usize, rw / 4, rw / 2, rw.saturating_sub(probe_len)] {
            let px = rx + frac_x.min(rw - probe_len);
            let s = &curr_fb[py * stride + px..py * stride + px + probe_len];
            if is_non_uniform(s) {
                chosen = Some((px, py));
                break;
            }
        }
        if chosen.is_some() {
            break;
        }
    }
    let (px, py) = chosen?;
    let probe = &curr_fb[py * stride + px..py * stride + px + probe_len];

    // Search candidate vertical offsets dy != 0, smallest magnitude first.
    let max_dy = (rh as i32) - 8;
    for mag in 1..=max_dy {
        for dy in [mag, -mag] {
            let src_py = py as i32 - dy;
            if src_py < ry as i32 || src_py >= (ry + rh) as i32 {
                continue;
            }
            let sp = src_py as usize;
            if &prev_fb[sp * stride + px..sp * stride + px + probe_len] != probe {
                continue;
            }
            // Verify full row at py and expand up and down.
            if curr_fb[py * stride + rx..py * stride + rx + rw]
                != prev_fb[sp * stride + rx..sp * stride + rx + rw]
            {
                continue;
            }
            let mut y0 = py;
            while y0 > ry {
                let ny = y0 - 1;
                let ns = ny as i32 - dy;
                if ns < 0 || ns as usize >= prev_fb.len() / stride {
                    break;
                }
                let nsu = ns as usize;
                if curr_fb[ny * stride + rx..ny * stride + rx + rw]
                    != prev_fb[nsu * stride + rx..nsu * stride + rx + rw]
                {
                    break;
                }
                y0 = ny;
            }
            let mut y1 = py + 1;
            while y1 < ry + rh {
                let ns = y1 as i32 - dy;
                if ns < 0 || ns as usize >= prev_fb.len() / stride {
                    break;
                }
                let nsu = ns as usize;
                if curr_fb[y1 * stride + rx..y1 * stride + rx + rw]
                    != prev_fb[nsu * stride + rx..nsu * stride + rx + rw]
                {
                    break;
                }
                y1 += 1;
            }
            let bh = y1 - y0;
            if bh >= 16 && bh * rw >= 1024 {
                return Some(CopyMatch {
                    dst: DamageRect::new(rect.x, y0 as u16, rect.w, bh as u16),
                    src_x: rect.x,
                    src_y: (y0 as i32 - dy) as u16,
                });
            }
        }
    }
    None
}

fn detect_2d_translation(
    prev_fb: &[u32],
    curr_fb: &[u32],
    fb_w: u16,
    fb_h: u16,
    rect: DamageRect,
) -> Option<CopyMatch> {
    let stride = usize::from(fb_w);
    let fbh = usize::from(fb_h);
    let rx = usize::from(rect.x);
    let ry = usize::from(rect.y);
    let rw = usize::from(rect.w);
    let rh = usize::from(rect.h);
    let probe_len = 8usize;
    if rw < probe_len || rh < 16 {
        return None;
    }

    // Collect up to 4 non-uniform 8-pixel probes across `rect` in `curr_fb`.
    let mut probes = Vec::new();
    let step_y = (rh / 5).max(8);
    let step_x = (rw / 5).max(8);
    let mut y = ry + 4;
    while y < ry + rh.saturating_sub(4) && probes.len() < 4 {
        let mut x = rx + 4;
        while x + probe_len <= rx + rw && probes.len() < 4 {
            let s = &curr_fb[y * stride + x..y * stride + x + probe_len];
            if is_non_uniform(s) && s[0] != s[probe_len - 1] {
                probes.push((x, y));
                break;
            }
            x += step_x;
        }
        y += step_y;
    }
    if probes.is_empty() {
        return None;
    }

    // Search `prev_fb` within `rect` (which spans old + new window bounds when coalesced).
    let mut best: Option<CopyMatch> = None;
    let mut best_area = 0u32;

    for &(px, py) in &probes {
        let probe = &curr_fb[py * stride + px..py * stride + px + probe_len];
        let p0 = probe[0];
        let p7 = probe[7];
        let mut hits = 0usize;
        for sy in ry..(ry + rh) {
            let row_off = sy * stride;
            let row = &prev_fb[row_off + rx..row_off + rx + rw];
            for off in 0..=(rw - probe_len) {
                if row[off] == p0 && row[off + 7] == p7 && &row[off..off + probe_len] == probe {
                    let sx = rx + off;
                    let dx = px as i32 - sx as i32;
                    let dy = py as i32 - sy as i32;
                    if dx == 0 && dy == 0 {
                        continue;
                    }
                    hits += 1;
                    if let Some(m) =
                        expand_2d_match(prev_fb, curr_fb, stride, fbh, rect, px, py, dx, dy)
                    {
                        let area = m.dst.area();
                        if area > best_area {
                            best_area = area;
                            best = Some(m);
                        }
                    }
                    if hits >= 3 {
                        break;
                    }
                }
            }
            if hits >= 3 {
                break;
            }
        }
        if best_area >= (rect.area() / 3) {
            break;
        }
    }
    best
}

#[allow(clippy::too_many_arguments)]
fn expand_2d_match(
    prev_fb: &[u32],
    curr_fb: &[u32],
    stride: usize,
    fb_h: usize,
    rect: DamageRect,
    px: usize,
    py: usize,
    dx: i32,
    dy: i32,
) -> Option<CopyMatch> {
    let rx = usize::from(rect.x);
    let ry = usize::from(rect.y);
    let rx_end = rx + usize::from(rect.w);
    let ry_end = ry + usize::from(rect.h);

    let valid_x = |x: usize| -> Option<usize> {
        let sx = x as i32 - dx;
        if sx >= 0 && (sx as usize) < stride {
            Some(sx as usize)
        } else {
            None
        }
    };
    let valid_y = |y: usize| -> Option<usize> {
        let sy = y as i32 - dy;
        if sy >= 0 && (sy as usize) < fb_h {
            Some(sy as usize)
        } else {
            None
        }
    };

    let sy = valid_y(py)?;
    // Expand horizontally on row py.
    let mut x0 = px;
    while x0 > rx {
        let nx = x0 - 1;
        let Some(nsx) = valid_x(nx) else { break };
        if curr_fb[py * stride + nx] != prev_fb[sy * stride + nsx] {
            break;
        }
        x0 = nx;
    }
    let mut x1 = px + 8;
    while x1 < rx_end {
        let Some(nsx) = valid_x(x1) else { break };
        if curr_fb[py * stride + x1] != prev_fb[sy * stride + nsx] {
            break;
        }
        x1 += 1;
    }
    let mw = x1 - x0;
    if mw < 32 {
        return None;
    }
    let sx0 = valid_x(x0)?;

    // Expand vertically keeping width mw.
    let mut y0 = py;
    while y0 > ry {
        let ny = y0 - 1;
        let Some(nsy) = valid_y(ny) else { break };
        if curr_fb[ny * stride + x0..ny * stride + x1]
            != prev_fb[nsy * stride + sx0..nsy * stride + sx0 + mw]
        {
            break;
        }
        y0 = ny;
    }
    let mut y1 = py + 1;
    while y1 < ry_end {
        let Some(nsy) = valid_y(y1) else { break };
        if curr_fb[y1 * stride + x0..y1 * stride + x1]
            != prev_fb[nsy * stride + sx0..nsy * stride + sx0 + mw]
        {
            break;
        }
        y1 += 1;
    }
    let mh = y1 - y0;
    if mh < 32 || mw * mh < 1024 {
        return None;
    }
    let sy0 = valid_y(y0)?;
    Some(CopyMatch {
        dst: DamageRect::new(x0 as u16, y0 as u16, mw as u16, mh as u16),
        src_x: sx0 as u16,
        src_y: sy0 as u16,
    })
}

/// Write an RFB rectangle header (12 bytes).
#[inline]
pub fn write_rect_header(x: u16, y: u16, w: u16, h: u16, encoding: i32, out: &mut Vec<u8>) {
    out.extend_from_slice(&x.to_be_bytes());
    out.extend_from_slice(&y.to_be_bytes());
    out.extend_from_slice(&w.to_be_bytes());
    out.extend_from_slice(&h.to_be_bytes());
    out.extend_from_slice(&encoding.to_be_bytes());
}

/// Encode a rectangle using RFB `Raw` (0).
pub fn encode_raw_rect(
    fb: &[u32],
    fb_w: u16,
    rect: DamageRect,
    pf: &PixelFormat,
    out: &mut Vec<u8>,
) {
    write_rect_header(rect.x, rect.y, rect.w, rect.h, ENC_RAW, out);
    let stride = usize::from(fb_w);
    let rx = usize::from(rect.x);
    let rw = usize::from(rect.w);
    for row in usize::from(rect.y)..usize::from(rect.y) + usize::from(rect.h) {
        let start = row * stride + rx;
        pf.write_pixels(&fb[start..start + rw], out);
    }
}

/// Encode a `CopyRect` (1) rectangle.
pub fn encode_copy_rect(dst: DamageRect, src_x: u16, src_y: u16, out: &mut Vec<u8>) {
    write_rect_header(dst.x, dst.y, dst.w, dst.h, ENC_COPY_RECT, out);
    out.extend_from_slice(&src_x.to_be_bytes());
    out.extend_from_slice(&src_y.to_be_bytes());
}

/// Encode a rectangle using RFB `Hextile` (5, RFC 6143 §7.7.4).
pub fn encode_hextile_rect(
    fb: &[u32],
    fb_w: u16,
    rect: DamageRect,
    pf: &PixelFormat,
    out: &mut Vec<u8>,
) {
    write_rect_header(rect.x, rect.y, rect.w, rect.h, ENC_HEXTILE, out);
    let stride = usize::from(fb_w);
    let bpp = pf.bytes_per_pixel();
    let mut prev_bg: Option<u32> = None;
    let mut prev_fg: Option<u32> = None;
    let mut tile = [0u32; 256];
    let mut subrects: Vec<(u32, u8, u8, u8, u8)> = Vec::with_capacity(64);
    let mut visited = [false; 256];

    let mut ty = usize::from(rect.y);
    let y_end = usize::from(rect.y) + usize::from(rect.h);
    let x_end = usize::from(rect.x) + usize::from(rect.w);

    while ty < y_end {
        let th = (y_end - ty).min(16);
        let mut tx = usize::from(rect.x);
        while tx < x_end {
            let tw = (x_end - tx).min(16);
            let n = tw * th;

            // Convert tile pixels into packed pixel values.
            for r in 0..th {
                let row_off = (ty + r) * stride + tx;
                for c in 0..tw {
                    tile[r * tw + c] = pf.encode_pixel(fb[row_off + c]);
                }
            }

            // Count distinct colors (up to 3 needed to classify monochrome / 2-color / multi-color).
            let mut colors: [(u32, u16); 16] = [(0, 0); 16];
            let mut color_count = 0usize;
            let mut overflow_colors = false;
            for &px in &tile[..n] {
                let mut found = false;
                for slot in &mut colors[..color_count] {
                    if slot.0 == px {
                        slot.1 += 1;
                        found = true;
                        break;
                    }
                }
                if !found {
                    if color_count < colors.len() {
                        colors[color_count] = (px, 1);
                        color_count += 1;
                    } else {
                        overflow_colors = true;
                    }
                }
            }

            // Case 1: Monochrome tile.
            if color_count == 1 && !overflow_colors {
                let bg = colors[0].0;
                if prev_bg == Some(bg) {
                    out.push(0x00);
                } else {
                    out.push(0x02); // BackgroundSpecified
                    pf.write_encoded_pixel(bg, out);
                    prev_bg = Some(bg);
                }
                tx += tw;
                continue;
            }

            // Pick most frequent color as background.
            let mut bg_idx = 0usize;
            for i in 1..color_count {
                if colors[i].1 > colors[bg_idx].1 {
                    bg_idx = i;
                }
            }
            let bg = colors[bg_idx].0;
            let raw_cost = 1 + n * bpp;

            // Extract maximal 2D non-background subrects.
            subrects.clear();
            visited[..n].fill(false);
            for r in 0..th {
                for c in 0..tw {
                    let idx = r * tw + c;
                    let col = tile[idx];
                    if visited[idx] || col == bg {
                        continue;
                    }
                    // Expand right
                    let mut w = 1usize;
                    while c + w < tw && !visited[r * tw + c + w] && tile[r * tw + c + w] == col {
                        w += 1;
                    }
                    // Expand down
                    let mut h = 1usize;
                    'down: while r + h < th {
                        for k in 0..w {
                            let i2 = (r + h) * tw + c + k;
                            if visited[i2] || tile[i2] != col {
                                break 'down;
                            }
                        }
                        h += 1;
                    }
                    for dr in 0..h {
                        for dc in 0..w {
                            visited[(r + dr) * tw + c + dc] = true;
                        }
                    }
                    subrects.push((col, c as u8, r as u8, w as u8, h as u8));
                }
            }

            let is_two_color = color_count == 2 && !overflow_colors;
            let need_bg = prev_bg != Some(bg);

            if is_two_color && subrects.len() <= 255 {
                let fg = colors[1 - bg_idx].0;
                let need_fg = prev_fg != Some(fg);
                let cost = 1
                    + if need_bg { bpp } else { 0 }
                    + if need_fg { bpp } else { 0 }
                    + 1
                    + subrects.len() * 2;
                if cost < raw_cost {
                    let mut flags = 0x08u8; // AnySubrects
                    if need_bg {
                        flags |= 0x02;
                    }
                    if need_fg {
                        flags |= 0x04;
                    }
                    out.push(flags);
                    if need_bg {
                        pf.write_encoded_pixel(bg, out);
                        prev_bg = Some(bg);
                    }
                    if need_fg {
                        pf.write_encoded_pixel(fg, out);
                        prev_fg = Some(fg);
                    }
                    out.push(subrects.len() as u8);
                    for &(_, x, y, w, h) in &subrects {
                        out.push((x << 4) | y);
                        out.push(((w - 1) << 4) | (h - 1));
                    }
                    tx += tw;
                    continue;
                }
            } else if !subrects.is_empty() && subrects.len() <= 255 {
                let cost = 1 + if need_bg { bpp } else { 0 } + 1 + subrects.len() * (bpp + 2);
                if cost < raw_cost {
                    let mut flags = 0x08u8 | 0x10u8; // AnySubrects | SubrectsColoured
                    if need_bg {
                        flags |= 0x02;
                    }
                    out.push(flags);
                    if need_bg {
                        pf.write_encoded_pixel(bg, out);
                        prev_bg = Some(bg);
                    }
                    prev_fg = None; // SubrectsColoured invalidates foreground state
                    out.push(subrects.len() as u8);
                    for &(col, x, y, w, h) in &subrects {
                        pf.write_encoded_pixel(col, out);
                        out.push((x << 4) | y);
                        out.push(((w - 1) << 4) | (h - 1));
                    }
                    tx += tw;
                    continue;
                }
            }

            // Fallback: Raw tile (invalidates bg/fg state).
            out.push(0x01);
            for &px in &tile[..n] {
                pf.write_encoded_pixel(px, out);
            }
            prev_bg = None;
            prev_fg = None;

            tx += tw;
        }
        ty += th;
    }
}

/// Encode a rectangle using RFB `Zlib` (6) over the client's persistent zlib stream.
pub fn encode_zlib_rect(
    fb: &[u32],
    fb_w: u16,
    rect: DamageRect,
    pf: &PixelFormat,
    zlib: &mut ZlibEncoder,
    scratch: &mut Vec<u8>,
    out: &mut Vec<u8>,
) {
    write_rect_header(rect.x, rect.y, rect.w, rect.h, ENC_ZLIB, out);
    scratch.clear();
    let stride = usize::from(fb_w);
    let rx = usize::from(rect.x);
    let rw = usize::from(rect.w);
    for row in usize::from(rect.y)..usize::from(rect.y) + usize::from(rect.h) {
        let start = row * stride + rx;
        pf.write_pixels(&fb[start..start + rw], scratch);
    }
    let len_pos = out.len();
    out.extend_from_slice(&[0u8; 4]);
    zlib.compress_sync_flush(scratch, out);
    let comp_len = (out.len() - len_pos - 4) as u32;
    out[len_pos..len_pos + 4].copy_from_slice(&comp_len.to_be_bytes());
}

/// Write a ZRLE base-255 run-length value (`run_len >= 1`).
#[inline]
fn write_zrle_run_length(run_len: usize, out: &mut Vec<u8>) {
    let mut rem = run_len - 1;
    while rem >= 255 {
        out.push(255);
        rem -= 255;
    }
    out.push(rem as u8);
}

/// Encode a rectangle using RFB `ZRLE` (16, RFC 6143 §7.7.6) over the client's
/// persistent zlib stream.
pub fn encode_zrle_rect(
    fb: &[u32],
    fb_w: u16,
    rect: DamageRect,
    pf: &PixelFormat,
    zlib: &mut ZlibEncoder,
    scratch: &mut Vec<u8>,
    out: &mut Vec<u8>,
) {
    write_rect_header(rect.x, rect.y, rect.w, rect.h, ENC_ZRLE, out);
    scratch.clear();
    let stride = usize::from(fb_w);
    let layout = pf.cpixel_layout();
    let cpx_len = layout.byte_len();

    let mut tile = [0u32; 64 * 64];
    let mut palette = [0u32; 128];
    let mut indices = [0u8; 64 * 64];

    let y_end = usize::from(rect.y) + usize::from(rect.h);
    let x_end = usize::from(rect.x) + usize::from(rect.w);

    let mut ty = usize::from(rect.y);
    while ty < y_end {
        let th = (y_end - ty).min(64);
        let mut tx = usize::from(rect.x);
        while tx < x_end {
            let tw = (x_end - tx).min(64);
            let n = tw * th;

            // Convert tile pixels and collect palette up to 127 colors.
            let mut pal_len = 0usize;
            let mut pal_overflow = false;
            for r in 0..th {
                let row_off = (ty + r) * stride + tx;
                for c in 0..tw {
                    let px = pf.encode_pixel(fb[row_off + c]);
                    let pos = r * tw + c;
                    tile[pos] = px;
                    if !pal_overflow {
                        if let Some(idx) = palette[..pal_len].iter().position(|&v| v == px) {
                            indices[pos] = idx as u8;
                        } else if pal_len < 127 {
                            palette[pal_len] = px;
                            indices[pos] = pal_len as u8;
                            pal_len += 1;
                        } else {
                            pal_overflow = true;
                        }
                    }
                }
            }

            // Subencoding 1: Solid tile.
            if !pal_overflow && pal_len == 1 {
                scratch.push(1);
                pf.write_encoded_cpixel(palette[0], layout, scratch);
                tx += tw;
                continue;
            }

            // Compute exact costs of candidate subencodings.
            let raw_cost = 1 + n * cpx_len;

            let packed_cost = if !pal_overflow && (2..=16).contains(&pal_len) {
                let bpp_bits = if pal_len == 2 {
                    1
                } else if pal_len <= 4 {
                    2
                } else {
                    4
                };
                let row_bytes = (tw * bpp_bits).div_ceil(8);
                Some(1 + pal_len * cpx_len + row_bytes * th)
            } else {
                None
            };

            let mut plain_rle_cost = 1usize;
            let mut pal_rle_cost = if !pal_overflow && (2..=127).contains(&pal_len) {
                Some(1 + pal_len * cpx_len)
            } else {
                None
            };
            {
                let mut i = 0;
                while i < n {
                    let v = tile[i];
                    let mut run = 1usize;
                    while i + run < n && tile[i + run] == v {
                        run += 1;
                    }
                    let len_bytes = (run - 1) / 255 + 1;
                    plain_rle_cost += cpx_len + len_bytes;
                    if let Some(ref mut prc) = pal_rle_cost {
                        *prc += if run == 1 { 1 } else { 1 + len_bytes };
                    }
                    i += run;
                }
            }

            // Pick minimum-size subencoding.
            let mut best_kind = 0u8; // 0=raw, 1=packed, 2=plain_rle, 3=pal_rle
            let mut best_cost = raw_cost;
            if let Some(c) = packed_cost
                && c < best_cost
            {
                best_cost = c;
                best_kind = 1;
            }
            if plain_rle_cost < best_cost {
                best_cost = plain_rle_cost;
                best_kind = 2;
            }
            if let Some(c) = pal_rle_cost
                && c < best_cost
            {
                best_kind = 3;
            }

            match best_kind {
                1 => {
                    // Packed palette (subencoding 2..=16)
                    scratch.push(pal_len as u8);
                    for &c in &palette[..pal_len] {
                        pf.write_encoded_cpixel(c, layout, scratch);
                    }
                    let bpp_bits: u32 = if pal_len == 2 {
                        1
                    } else if pal_len <= 4 {
                        2
                    } else {
                        4
                    };
                    for r in 0..th {
                        let mut byte = 0u8;
                        let mut shift = 8u32;
                        for c in 0..tw {
                            shift -= bpp_bits;
                            byte |= indices[r * tw + c] << shift;
                            if shift == 0 {
                                scratch.push(byte);
                                byte = 0;
                                shift = 8;
                            }
                        }
                        if shift < 8 {
                            scratch.push(byte);
                        }
                    }
                }
                2 => {
                    // Plain RLE (subencoding 128)
                    scratch.push(128);
                    let mut i = 0;
                    while i < n {
                        let v = tile[i];
                        let mut run = 1usize;
                        while i + run < n && tile[i + run] == v {
                            run += 1;
                        }
                        pf.write_encoded_cpixel(v, layout, scratch);
                        write_zrle_run_length(run, scratch);
                        i += run;
                    }
                }
                3 => {
                    // Palette RLE (subencoding 128 + pal_len)
                    scratch.push(128 + pal_len as u8);
                    for &c in &palette[..pal_len] {
                        pf.write_encoded_cpixel(c, layout, scratch);
                    }
                    let mut i = 0;
                    while i < n {
                        let idx = indices[i];
                        let mut run = 1usize;
                        while i + run < n && indices[i + run] == idx {
                            run += 1;
                        }
                        if run == 1 {
                            scratch.push(idx);
                        } else {
                            scratch.push(idx | 0x80);
                            write_zrle_run_length(run, scratch);
                        }
                        i += run;
                    }
                }
                _ => {
                    // Raw (subencoding 0)
                    scratch.push(0);
                    for &px in &tile[..n] {
                        pf.write_encoded_cpixel(px, layout, scratch);
                    }
                }
            }

            tx += tw;
        }
        ty += th;
    }

    let len_pos = out.len();
    out.extend_from_slice(&[0u8; 4]);
    zlib.compress_sync_flush(scratch, out);
    let comp_len = (out.len() - len_pos - 4) as u32;
    out[len_pos..len_pos + 4].copy_from_slice(&comp_len.to_be_bytes());
}

/// Write a `Cursor` (-239) pseudo-encoding rectangle with a clean 12x16 arrow cursor.
pub fn write_cursor_pseudo_rect(pf: &PixelFormat, out: &mut Vec<u8>) {
    // 12x16 pointer bitmap: '.' transparent, '#' black border, '@' white interior.
    const W: u16 = 12;
    const H: u16 = 16;
    const ROWS: [&[u8; 12]; 16] = [
        b"#...........",
        b"##..........",
        b"#@#.........",
        b"#@@#........",
        b"#@@@#.......",
        b"#@@@@#......",
        b"#@@@@@#.....",
        b"#@@@@@@#....",
        b"#@@@@@@@#...",
        b"#@@@@@@@@#..",
        b"#@@@@#####..",
        b"#@@#@#......",
        b"#@#.#@#.....",
        b"##..#@#.....",
        b"#....#@#....",
        b".....###....",
    ];
    // Hotspot at (0, 0)
    write_rect_header(0, 0, W, H, PSEUDO_CURSOR, out);
    for row in &ROWS {
        for &ch in *row {
            let argb = match ch {
                b'@' => 0xFFFF_FFFF,
                _ => 0xFF00_0000,
            };
            pf.write_pixel(argb, out);
        }
    }
    // 1-bit transparency bitmask, MSB-first, padded per row (`ceil(12/8) = 2` bytes/row).
    for row in &ROWS {
        let mut b0 = 0u8;
        let mut b1 = 0u8;
        for (i, &ch) in row.iter().enumerate() {
            if ch != b'.' {
                if i < 8 {
                    b0 |= 1 << (7 - i);
                } else {
                    b1 |= 1 << (15 - i);
                }
            }
        }
        out.push(b0);
        out.push(b1);
    }
}

/// Write a `DesktopSize` (-223) pseudo-encoding rectangle.
pub fn write_desktop_size_rect(width: u16, height: u16, out: &mut Vec<u8>) {
    write_rect_header(0, 0, width, height, PSEUDO_DESKTOP_SIZE, out);
}

/// Write an `ExtendedDesktopSize` (-308) pseudo-encoding rectangle (single screen).
///
/// `reason`: `0` = server-initiated, `1` = client-initiated, `2` = other client.
/// `status`: `0` = no error, `1` = resize administratively prohibited.
pub fn write_extended_desktop_size_rect(
    width: u16,
    height: u16,
    reason: u16,
    status: u16,
    out: &mut Vec<u8>,
) {
    write_rect_header(
        reason,
        status,
        width,
        height,
        PSEUDO_EXTENDED_DESKTOP_SIZE,
        out,
    );
    out.push(1); // number-of-screens = 1
    out.extend_from_slice(&[0, 0, 0]); // padding
    out.extend_from_slice(&1u32.to_be_bytes()); // screen id = 1
    out.extend_from_slice(&0u16.to_be_bytes()); // x = 0
    out.extend_from_slice(&0u16.to_be_bytes()); // y = 0
    out.extend_from_slice(&width.to_be_bytes());
    out.extend_from_slice(&height.to_be_bytes());
    out.extend_from_slice(&0u32.to_be_bytes()); // flags = 0
}

/// Write a `LastRect` (-224) pseudo-encoding marker.
pub fn write_last_rect(out: &mut Vec<u8>) {
    write_rect_header(0, 0, 0, 0, PSEUDO_LAST_RECT, out);
}

/// Context for encoding a complete `FramebufferUpdate` message.
pub struct UpdateBuild<'a> {
    /// Current screen framebuffer (`fb_w * fb_h` `0xAARRGGBB` pixels).
    pub curr_fb: &'a [u32],
    /// Previous screen framebuffer for CopyRect detection.
    pub prev_fb: &'a [u32],
    /// Screen width in pixels.
    pub fb_w: u16,
    /// Screen height in pixels.
    pub fb_h: u16,
    /// Client pixel format.
    pub pf: &'a PixelFormat,
    /// Client negotiated encodings.
    pub caps: ClientEncodings,
    /// True when client framebuffer matches `prev_fb` so CopyRect is exact.
    pub allow_copy_rect: bool,
    /// Send `Cursor` pseudo-rect in this update.
    pub send_cursor: bool,
    /// Send `DesktopSize` or `ExtendedDesktopSize` `(reason, status)` in this update.
    pub send_desktop_size: Option<(u16, u16)>,
}

/// Encode a full RFB `FramebufferUpdate` message for `rects` into `out`.
///
/// Returns the number of rectangles emitted (excluding `LastRect`).
#[allow(clippy::too_many_arguments)]
pub fn build_framebuffer_update(
    ctx: &UpdateBuild<'_>,
    rects: &[DamageRect],
    zlib_enc: &mut ZlibEncoder,
    zrle_enc: &mut ZlibEncoder,
    scratch: &mut Vec<u8>,
    out: &mut Vec<u8>,
) -> usize {
    let header_pos = out.len();
    out.push(s2c::FRAMEBUFFER_UPDATE);
    out.push(0); // padding
    out.extend_from_slice(&0u16.to_be_bytes()); // placeholder count

    let mut rect_count = 0usize;

    // Pseudo-encoding: DesktopSize / ExtendedDesktopSize
    if let Some((reason, status)) = ctx.send_desktop_size {
        if ctx.caps.extended_desktop_size {
            write_extended_desktop_size_rect(ctx.fb_w, ctx.fb_h, reason, status, out);
            rect_count += 1;
        } else if ctx.caps.desktop_size {
            write_desktop_size_rect(ctx.fb_w, ctx.fb_h, out);
            rect_count += 1;
        }
    }

    // Pseudo-encoding: Cursor
    if ctx.send_cursor && ctx.caps.cursor {
        write_cursor_pseudo_rect(ctx.pf, out);
        rect_count += 1;
    }

    // First pass: collect CopyRect matches (emitted before pixel rects so source
    // pixels on the client are never overwritten before copying) and remaining pixel rects.
    let mut copy_ops: Vec<CopyMatch> = Vec::new();
    let mut pixel_rects: Vec<DamageRect> = Vec::new();

    if ctx.allow_copy_rect && ctx.caps.copy_rect && rects.len() <= 2 {
        for &r in rects {
            if let Some(m) = detect_copy_rect(ctx.prev_fb, ctx.curr_fb, ctx.fb_w, ctx.fb_h, r) {
                // Ensure multiple CopyRects do not clobber each other's source.
                let src_rect = DamageRect::new(m.src_x, m.src_y, m.dst.w, m.dst.h);
                let conflicts = copy_ops
                    .iter()
                    .any(|prev| prev.dst.intersect(src_rect).is_some());
                if !conflicts {
                    copy_ops.push(m);
                    r.subtract(m.dst, &mut pixel_rects);
                    continue;
                }
            }
            pixel_rects.push(r);
        }
    } else {
        pixel_rects.extend_from_slice(rects);
    }

    for m in copy_ops {
        encode_copy_rect(m.dst, m.src_x, m.src_y, out);
        rect_count += 1;
    }

    for r in pixel_rects {
        match ctx.caps.primary {
            PixelEncoding::Raw => encode_raw_rect(ctx.curr_fb, ctx.fb_w, r, ctx.pf, out),
            PixelEncoding::Hextile => encode_hextile_rect(ctx.curr_fb, ctx.fb_w, r, ctx.pf, out),
            PixelEncoding::Zlib => {
                encode_zlib_rect(ctx.curr_fb, ctx.fb_w, r, ctx.pf, zlib_enc, scratch, out);
            }
            PixelEncoding::Zrle => {
                encode_zrle_rect(ctx.curr_fb, ctx.fb_w, r, ctx.pf, zrle_enc, scratch, out);
            }
        }
        rect_count += 1;
    }

    if ctx.caps.last_rect {
        write_last_rect(out);
        out[header_pos + 2..header_pos + 4].copy_from_slice(&0xFFFFu16.to_be_bytes());
    } else {
        let count_u16 = rect_count.min(usize::from(u16::MAX)) as u16;
        out[header_pos + 2..header_pos + 4].copy_from_slice(&count_u16.to_be_bytes());
    }
    rect_count
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn damage_region_coalesces_and_caps_rects() {
        let mut dmg = DamageRegion::new();
        for i in 0..100u16 {
            dmg.add_rect(
                DamageRect::new((i * 11) % 1200, (i * 7) % 700, 10, 10),
                1280,
                720,
            );
        }
        assert!(dmg.len() <= MAX_DAMAGE_RECTS);
        let taken = dmg.take_for_request(DamageRect::new(0, 0, 1280, 720));
        assert!(!taken.is_empty());
        assert!(dmg.is_empty());
    }

    #[test]
    fn copy_rect_detects_vertical_scroll() {
        let w = 256u16;
        let h = 256u16;
        let mut prev = vec![0u32; usize::from(w) * usize::from(h)];
        for y in 0..usize::from(h) {
            for x in 0..usize::from(w) {
                prev[y * usize::from(w) + x] = 0xFF00_0000 | ((y as u32) << 8) | (x as u32);
            }
        }
        // Scroll up by 20 pixels inside [16..240, 16..240].
        let mut curr = prev.clone();
        for y in 16..220usize {
            let src_y = y + 20;
            for x in 16..240usize {
                curr[y * usize::from(w) + x] = prev[src_y * usize::from(w) + x];
            }
        }
        for y in 220..240usize {
            for x in 16..240usize {
                curr[y * usize::from(w) + x] = 0xFF20_3040;
            }
        }
        let rect = DamageRect::new(16, 16, 224, 224);
        let m = detect_copy_rect(&prev, &curr, w, h, rect).expect("should detect scroll");
        assert_eq!(m.dst, DamageRect::new(16, 16, 224, 204));
        assert_eq!((m.src_x, m.src_y), (16, 36));
    }

    #[test]
    fn copy_rect_detects_window_move() {
        let w = 320u16;
        let h = 240u16;
        let mut prev = vec![0xFF10_1418u32; usize::from(w) * usize::from(h)];
        let mut curr = vec![0xFF10_1418u32; usize::from(w) * usize::from(h)];
        // Draw a 100x80 patterned window at (20, 30) in prev and at (60, 50) in curr.
        for wy in 0..80usize {
            for wx in 0..100usize {
                let px = 0xFF00_0000
                    | (((wx * 3) as u32 & 0xFF) << 16)
                    | (((wy * 5) as u32 & 0xFF) << 8)
                    | ((wx ^ wy) as u32 & 0xFF);
                prev[(30 + wy) * usize::from(w) + (20 + wx)] = px;
                curr[(50 + wy) * usize::from(w) + (60 + wx)] = px;
            }
        }
        let union = DamageRect::new(20, 30, 140, 100);
        let m = detect_copy_rect(&prev, &curr, w, h, union).expect("should detect window move");
        assert!(m.dst.contains(DamageRect::new(60, 50, 100, 80)));
        assert_eq!(m.dst.x as i32 - m.src_x as i32, 40);
        assert_eq!(m.dst.y as i32 - m.src_y as i32, 20);
        for dy in 0..usize::from(m.dst.h) {
            for dx in 0..usize::from(m.dst.w) {
                let c =
                    curr[(usize::from(m.dst.y) + dy) * usize::from(w) + usize::from(m.dst.x) + dx];
                let pr =
                    prev[(usize::from(m.src_y) + dy) * usize::from(w) + usize::from(m.src_x) + dx];
                assert_eq!(c, pr);
            }
        }
    }
}
