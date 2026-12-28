//! Drawing with a clip, a position and a scale.

use crate::color::Color;
use crate::corners::Corners;
use crate::geom::{Point, Rect, RectF, round};
use crate::image::{Image, Mask, Rotation};
use crate::paint::{BlendMode, LIMIT, Paint, Painter, Shader, Sink, Transform, snap};
use crate::path::{Path, Polylines, Radii};
use crate::pixel;
use crate::raster::{FillRule, Rasterizer};
use crate::resample::Resampler;
use crate::shadow::{self, Shadow, ShadowCache};
use crate::stroke::{self, Pen, Stroke};
use crate::surface::Surface;
use alloc::vec::Vec;

/// Curves are replaced by lines no further from them than this, in pixels.
const TOLERANCE: f32 = 0.05;

/// False for zero, negative numbers and NaN.
fn positive(v: f32) -> bool {
    v > 0.0
}

#[derive(Clone, Copy)]
struct State {
    clip: Rect,
    transform: Transform,
    blend: BlendMode,
    snap: bool,
}

/// One side of a rectangle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    /// The left side.
    Left,
    /// The upper side.
    Top,
    /// The right side.
    Right,
    /// The lower side.
    Bottom,
}

/// Draws on a surface.
///
/// Positions and lengths are logical units. A logical point ends up on the
/// surface at `point * scale + translation`. The clip is kept in surface
/// pixels, nothing outside it is ever changed.
///
/// Rectangles and rounded rectangles are snapped to whole pixels unless
/// [`Canvas::set_snap`] turns that off, so borders and hairlines stay crisp at
/// scales like 1.25. Paths, circles and lines are never snapped.
///
/// Borders of shapes ([`Canvas::stroke_rect`] and friends) lie inside the
/// shape. Lines and paths are stroked centred on their geometry.
pub struct Canvas<'a> {
    data: &'a mut [u32],
    width: i32,
    height: i32,
    stride: usize,
    state: State,
    saved: Vec<State>,
    raster: Rasterizer,
    lines: Polylines,
    dashes: Polylines,
    path: Path,
    scratch: Vec<u32>,
    corners: Corners,
}

impl<'a> Canvas<'a> {
    /// A canvas over the whole surface with scale 1 and no translation.
    pub fn new(surface: &'a mut Surface<'_>) -> Canvas<'a> {
        surface.canvas()
    }

    /// The caller has checked that the slice holds the image.
    pub(crate) fn from_parts(
        data: &'a mut [u32],
        width: i32,
        height: i32,
        stride: usize,
    ) -> Canvas<'a> {
        Canvas {
            data,
            width,
            height,
            stride,
            state: State {
                // Normalised, so that a surface without pixels has no clip.
                clip: Rect::from_size(width, height).intersect(Rect::from_size(width, height)),
                transform: Transform::IDENTITY,
                blend: BlendMode::SourceOver,
                snap: true,
            },
            saved: Vec::new(),
            raster: Rasterizer::default(),
            lines: Polylines::default(),
            dashes: Polylines::default(),
            path: Path::new(),
            scratch: Vec::new(),
            corners: Corners::default(),
        }
    }

    /// Width of the surface in pixels.
    pub fn width(&self) -> i32 {
        self.width
    }

    /// Height of the surface in pixels.
    pub fn height(&self) -> i32 {
        self.height
    }

    // State

    /// Remembers clip, translation, scale, blend mode and snapping.
    pub fn save(&mut self) {
        self.saved.push(self.state);
    }

    /// Returns to the state of the matching [`Canvas::save`]. Without one it
    /// does nothing.
    pub fn restore(&mut self) {
        if let Some(state) = self.saved.pop() {
            self.state = state;
        }
    }

    /// Moves the origin by `dx`, `dy` logical units. Values that are not finite
    /// are ignored.
    pub fn translate(&mut self, dx: f32, dy: f32) {
        let t = &mut self.state.transform;
        let (tx, ty) = (t.tx + dx * t.scale, t.ty + dy * t.scale);
        if tx.is_finite() && ty.is_finite() {
            t.tx = tx;
            t.ty = ty;
        }
    }

    /// Multiplies the scale. Factors that are not positive and finite are
    /// ignored. The total stays between 0.0001 and 10000.
    pub fn scale(&mut self, factor: f32) {
        if factor > 0.0 && factor.is_finite() {
            let t = &mut self.state.transform;
            t.scale = (t.scale * factor).clamp(1.0e-4, 1.0e4);
        }
    }

    /// Surface pixels per logical unit.
    pub fn scale_factor(&self) -> f32 {
        self.state.transform.scale
    }

    /// Where a logical point lies on the surface.
    pub fn to_device(&self, x: f32, y: f32) -> Point {
        self.state.transform.point(Point::new(x, y))
    }

    /// Chooses how paint combines with what is there.
    pub fn set_blend(&mut self, blend: BlendMode) {
        self.state.blend = blend;
    }

    /// Turns the snapping of rectangles to whole pixels on or off. It is on by
    /// default. Turn it off for smooth motion or exact area coverage.
    pub fn set_snap(&mut self, on: bool) {
        self.state.snap = on;
    }

    /// Restricts drawing to the part of the current clip inside `rect`. Its
    /// edges are rounded to whole pixels, so clips that touch in logical units
    /// share no pixel and leave no gap.
    pub fn clip_rect(&mut self, rect: impl Into<RectF>) {
        let r = self.state.transform.rect(rect.into()).round();
        self.clip_device(r);
    }

    /// Restricts drawing to the part of the current clip inside a rectangle of
    /// surface pixels, such as a damaged area.
    pub fn clip_device(&mut self, rect: Rect) {
        self.state.clip = self.state.clip.intersect(rect);
    }

    /// The current clip in surface pixels.
    pub fn clip_bounds(&self) -> Rect {
        self.state.clip
    }

    /// False when nothing drawn inside `rect` could show. Use it to skip work.
    pub fn is_visible(&self, rect: impl Into<RectF>) -> bool {
        self.state
            .transform
            .rect(rect.into())
            .round_out()
            .intersects(self.state.clip)
    }

    // Internal helpers

    /// A rectangle in surface pixels, snapped when that is on.
    fn device(&self, rect: RectF) -> RectF {
        let r = self.state.transform.rect(rect);
        if self.state.snap { snap(r) } else { r }
    }

    /// The width of a border in surface pixels.
    fn border(&self, width: f32) -> f32 {
        let w = width * self.state.transform.scale;
        if !positive(w) {
            0.0
        } else if self.state.snap {
            // 1.25 and 1.5 stay one pixel, 1.75 becomes two.
            libm::floorf(w.min(LIMIT) + 0.25).max(1.0)
        } else {
            w.min(LIMIT)
        }
    }

    fn painter<'s, 'p>(&'s mut self, shader: Shader<'p>) -> Painter<'s, 'p> {
        Painter {
            data: self.data,
            stride: self.stride,
            shader,
            blend: self.state.blend,
            scratch: &mut self.scratch,
        }
    }

    fn fill_raster(&mut self, paint: Paint<'_>, rule: FillRule) {
        let clip = self.state.clip;
        let area = self.raster.bounds().intersect(clip);
        if area.is_empty() {
            return;
        }
        let shader = Shader::new(paint, self.state.transform, area.x, area.right());
        let mut painter = Painter {
            data: self.data,
            stride: self.stride,
            shader,
            blend: self.state.blend,
            scratch: &mut self.scratch,
        };
        self.raster.fill(clip, rule, &mut painter);
    }

    /// Fills an axis parallel rectangle given in surface pixels, with exact
    /// coverage of the edge pixels.
    fn fill_device_rect(&mut self, r: RectF, paint: Paint<'_>) {
        let clip = self.state.clip;
        let x0 = r.x.max(clip.x as f32);
        let y0 = r.y.max(clip.y as f32);
        let x1 = r.right().min(clip.right() as f32);
        let y1 = r.bottom().min(clip.bottom() as f32);
        if !(x1 > x0 && y1 > y0) || clip.is_empty() {
            return;
        }
        let area = RectF::from_edges(x0, y0, x1, y1)
            .round_out()
            .intersect(clip);
        if area.is_empty() {
            return;
        }
        let (left, right) = (area.x, area.right());
        // Columns that the rectangle covers completely.
        let full_left = if x0 > left as f32 { left + 1 } else { left };
        let full_right = if x1 < right as f32 { right - 1 } else { right };
        let shader = Shader::new(paint, self.state.transform, left, right);
        let mut painter = self.painter(shader);
        for y in area.y..area.bottom() {
            let cy = y1.min(y as f32 + 1.0) - y0.max(y as f32);
            let cover = |w: f32| (w * cy * 255.0 + 0.5).clamp(0.0, 255.0) as u8;
            if right - left == 1 {
                painter.run(y, left, right, cover(x1 - x0));
                continue;
            }
            if full_left > left {
                painter.run(y, left, full_left, cover(full_left as f32 - x0));
            }
            painter.run(y, full_left, full_right, cover(1.0));
            if full_right < right {
                painter.run(y, full_right, right, cover(x1 - full_right as f32));
            }
        }
    }

    /// The fast way for rounded rectangles on whole pixels. False when the
    /// shape needs the general one.
    fn fill_corners(&mut self, r: RectF, radii: Radii, border: f32, paint: Paint<'_>) -> bool {
        let rect = r.round();
        let clip = self.state.clip;
        let area = rect.intersect(clip);
        let shader = Shader::new(paint, self.state.transform, area.x, area.right());
        let mut painter = Painter {
            data: self.data,
            stride: self.stride,
            shader,
            blend: self.state.blend,
            scratch: &mut self.scratch,
        };
        let radii = [
            radii.top_left,
            radii.top_right,
            radii.bottom_right,
            radii.bottom_left,
        ];
        self.corners
            .draw(&mut painter, clip, rect, radii, border as i32)
    }

    /// Fills the outline in `self.path`, which is in surface pixels.
    fn fill_device_path(&mut self, rule: FillRule, paint: Paint<'_>) {
        self.path.flatten(|p| p, TOLERANCE, &mut self.lines);
        self.add_polygons();
        self.fill_raster(paint, rule);
    }

    /// Fills between the two outlines in `self.path`, the second one inside
    /// the first. The inner one is turned around so that in pixels both edges
    /// cross, its area is subtracted.
    fn fill_device_ring(&mut self, paint: Paint<'_>) {
        self.path.flatten(|p| p, TOLERANCE, &mut self.lines);
        if let Some(inner) = self.lines.parts.get(1) {
            self.lines.points[inner.start..inner.end].reverse();
        }
        self.add_polygons();
        self.fill_raster(paint, FillRule::NonZero);
    }

    fn add_polygons(&mut self) {
        self.raster.reset();
        for part in &self.lines.parts {
            self.raster
                .polygon(&self.lines.points[part.start..part.end]);
        }
    }

    // Shapes

    /// Fills the clip with a colour, replacing what was there.
    pub fn clear(&mut self, color: Color) {
        let clip = self.state.clip;
        let p = color.premultiplied();
        for y in clip.y..clip.bottom() {
            let start = y as usize * self.stride;
            self.data[start + clip.x as usize..start + clip.right() as usize].fill(p);
        }
    }

    /// Fills a rectangle.
    pub fn fill_rect<'p>(&mut self, rect: impl Into<RectF>, paint: impl Into<Paint<'p>>) {
        let r = self.device(rect.into());
        self.fill_device_rect(r, paint.into());
    }

    /// Draws a border of `width` inside a rectangle.
    pub fn stroke_rect<'p>(
        &mut self,
        rect: impl Into<RectF>,
        width: f32,
        paint: impl Into<Paint<'p>>,
    ) {
        self.stroke_round_rect(rect, Radii::default(), width, paint);
    }

    /// Fills a rounded rectangle. A number as `radii` rounds all corners alike.
    pub fn fill_round_rect<'p>(
        &mut self,
        rect: impl Into<RectF>,
        radii: impl Into<Radii>,
        paint: impl Into<Paint<'p>>,
    ) {
        let r = self.device(rect.into());
        let scale = self.state.transform.scale;
        let radii = radii.into().map(|v| v * scale).fitted(r.w, r.h);
        let paint = paint.into();
        if radii.is_square() {
            self.fill_device_rect(r, paint);
        } else if !(self.state.snap && self.fill_corners(r, radii, 0.0, paint)) {
            self.path.clear();
            self.path.round_rect(r, radii);
            self.fill_device_path(FillRule::NonZero, paint);
        }
    }

    /// Draws a border of `width` inside a rounded rectangle.
    pub fn stroke_round_rect<'p>(
        &mut self,
        rect: impl Into<RectF>,
        radii: impl Into<Radii>,
        width: f32,
        paint: impl Into<Paint<'p>>,
    ) {
        let paint = paint.into();
        let r = self.device(rect.into());
        let scale = self.state.transform.scale;
        let radii = radii.into().map(|v| v * scale).fitted(r.w, r.h);
        let w = self.border(width);
        if r.is_empty() || w <= 0.0 {
            return;
        }
        let inner = r.inset(w);
        let inner_radii = radii.map(|v| (v - w).max(0.0));
        if radii.is_square() {
            if inner.is_empty() {
                self.fill_device_rect(r, paint);
                return;
            }
            if self.state.snap {
                // Four strips that do not overlap.
                for strip in [
                    RectF::from_edges(r.x, r.y, r.right(), inner.y),
                    RectF::from_edges(r.x, inner.bottom(), r.right(), r.bottom()),
                    RectF::from_edges(r.x, inner.y, inner.x, inner.bottom()),
                    RectF::from_edges(inner.right(), inner.y, r.right(), inner.bottom()),
                ] {
                    self.fill_device_rect(strip, paint);
                }
                return;
            }
        } else if self.state.snap && !inner.is_empty() && self.fill_corners(r, radii, w, paint) {
            return;
        }
        self.path.clear();
        self.path.round_rect(r, radii);
        self.path.round_rect(inner, inner_radii);
        self.fill_device_ring(paint);
    }

    /// Fills a circle.
    pub fn fill_circle<'p>(&mut self, cx: f32, cy: f32, radius: f32, paint: impl Into<Paint<'p>>) {
        self.fill_ellipse(cx, cy, radius, radius, paint);
    }

    /// Draws a ring of `width` inside a circle.
    pub fn stroke_circle<'p>(
        &mut self,
        cx: f32,
        cy: f32,
        radius: f32,
        width: f32,
        paint: impl Into<Paint<'p>>,
    ) {
        self.stroke_ellipse(cx, cy, radius, radius, width, paint);
    }

    /// Fills an ellipse.
    pub fn fill_ellipse<'p>(
        &mut self,
        cx: f32,
        cy: f32,
        rx: f32,
        ry: f32,
        paint: impl Into<Paint<'p>>,
    ) {
        if !(cx.is_finite() && cy.is_finite() && positive(rx) && positive(ry)) {
            return;
        }
        let c = self.to_device(cx, cy);
        let scale = self.state.transform.scale;
        // Only now, `min` would turn a NaN radius into the largest one.
        let (rx, ry) = ((rx * scale).min(LIMIT), (ry * scale).min(LIMIT));
        self.path.clear();
        self.path.ellipse(c.x, c.y, rx, ry);
        self.fill_device_path(FillRule::NonZero, paint.into());
    }

    /// Draws a ring of `width` inside an ellipse.
    pub fn stroke_ellipse<'p>(
        &mut self,
        cx: f32,
        cy: f32,
        rx: f32,
        ry: f32,
        width: f32,
        paint: impl Into<Paint<'p>>,
    ) {
        if !(cx.is_finite() && cy.is_finite() && positive(rx) && positive(ry)) {
            return;
        }
        let c = self.to_device(cx, cy);
        let scale = self.state.transform.scale;
        let (rx, ry) = ((rx * scale).min(LIMIT), (ry * scale).min(LIMIT));
        let w = width * scale;
        if !positive(w) {
            return;
        }
        self.path.clear();
        self.path.ellipse(c.x, c.y, rx, ry);
        self.path.ellipse(c.x, c.y, rx - w, ry - w);
        self.fill_device_ring(paint.into());
    }

    /// A straight line of `width` centred between its ends, with butt ends.
    /// For crisp horizontal and vertical lines use [`Canvas::hline`] and
    /// [`Canvas::vline`].
    pub fn line<'p>(
        &mut self,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        width: f32,
        paint: impl Into<Paint<'p>>,
    ) {
        if !(x0.is_finite() && y0.is_finite() && x1.is_finite() && y1.is_finite()) {
            return;
        }
        let mut path = core::mem::take(&mut self.path);
        path.clear();
        path.move_to(x0, y0);
        path.line_to(x1, y1);
        self.stroke_path(&path, &Stroke::new(width), paint);
        self.path = path;
    }

    /// Thickness of a hairline in pixels.
    fn hairline(&self) -> i32 {
        libm::floorf(self.state.transform.scale + 0.25).max(1.0) as i32
    }

    /// A crisp horizontal hairline of `length` with its top edge at `y`. It is
    /// one pixel thick at scales up to 1.5.
    pub fn hline(&mut self, x: f32, y: f32, length: f32, color: Color) {
        if !(positive(length) && x.is_finite() && y.is_finite()) {
            return;
        }
        let a = self.to_device(x, y);
        let b = self.to_device(x + length, y);
        let top = round(a.y);
        let r = Rect::from_edges(round(a.x), top, round(b.x), top + self.hairline());
        self.fill_device_rect(r.into(), Paint::Solid(color));
    }

    /// A crisp vertical hairline of `length` with its left edge at `x`.
    pub fn vline(&mut self, x: f32, y: f32, length: f32, color: Color) {
        if !(positive(length) && x.is_finite() && y.is_finite()) {
            return;
        }
        let a = self.to_device(x, y);
        let b = self.to_device(x, y + length);
        let left = round(a.x);
        let r = Rect::from_edges(left, round(a.y), left + self.hairline(), round(b.y));
        self.fill_device_rect(r.into(), Paint::Solid(color));
    }

    /// A crisp hairline along one side of a rectangle, inside it and flush with
    /// its edge at every scale. Use it for separators, such as under a title bar
    /// or beside a sidebar: the rectangle is snapped exactly like a filled one,
    /// so no sliver of background shows between the line and the edge.
    pub fn edge_line(&mut self, rect: impl Into<RectF>, side: Side, color: Color) {
        let r = snap(self.state.transform.rect(rect.into())).round();
        let t = self.hairline();
        let strip = match side {
            Side::Left => r.split_left(t).0,
            Side::Top => r.split_top(t).0,
            Side::Right => r.split_right(t).0,
            Side::Bottom => r.split_bottom(t).0,
        };
        self.fill_device_rect(strip.into(), Paint::Solid(color));
    }

    /// Fills the inside of a path. Open subpaths are closed with a line.
    pub fn fill_path<'p>(&mut self, path: &Path, rule: FillRule, paint: impl Into<Paint<'p>>) {
        let t = self.state.transform;
        path.flatten(|p| t.point(p), TOLERANCE, &mut self.lines);
        self.add_polygons();
        self.fill_raster(paint.into(), rule);
    }

    /// Draws along a path.
    pub fn stroke_path<'p>(&mut self, path: &Path, stroke: &Stroke, paint: impl Into<Paint<'p>>) {
        let t = self.state.transform;
        let half = stroke.width * t.scale * 0.5;
        if !positive(half) {
            return;
        }
        path.flatten(|p| t.point(p), TOLERANCE, &mut self.lines);
        let dashed = !stroke.dash.is_empty() && {
            let pattern: Vec<f32> = stroke.dash.iter().map(|v| v * t.scale).collect();
            let offset = stroke.dash_offset * t.scale;
            stroke::dash(&self.lines, &pattern, offset, &mut self.dashes)
        };
        let pen = Pen {
            half: half.min(LIMIT),
            cap: stroke.cap,
            join: stroke.join,
            miter_limit: stroke.miter_limit,
            tolerance: TOLERANCE,
        };
        self.raster.reset();
        let lines = if dashed { &self.dashes } else { &self.lines };
        stroke::outline(lines, pen, &mut self.raster);
        self.fill_raster(paint.into(), FillRule::NonZero);
    }

    /// Draws the soft shadow of a rounded rectangle. Call it before painting
    /// the rectangle itself: the area that an opaque box would hide is left
    /// out. See [`Shadow`].
    pub fn shadow(
        &mut self,
        rect: impl Into<RectF>,
        radii: impl Into<Radii>,
        shadow: &Shadow,
        cache: &mut ShadowCache,
    ) {
        let transform = self.state.transform;
        let clip = self.state.clip;
        let mut painter = self.painter(Shader::Solid(shadow.color.premultiplied()));
        painter.blend = BlendMode::SourceOver;
        shadow::draw(
            &mut painter,
            clip,
            transform,
            rect.into(),
            radii.into(),
            shadow,
            cache,
        );
    }

    // Images and masks

    /// The device pixel at which something placed at a logical point starts,
    /// or `None` when the point is not finite.
    fn origin(&self, x: f32, y: f32) -> Option<(i32, i32)> {
        let p = self.to_device(x, y);
        (x.is_finite() && y.is_finite()).then_some((round(p.x), round(p.y)))
    }

    fn composite(
        data: &mut [u32],
        stride: usize,
        blend: BlendMode,
        area: Rect,
        y: i32,
        source: &[u32],
        opacity: u8,
    ) {
        let start = y as usize * stride + area.x as usize;
        let dst = &mut data[start..start + area.w as usize];
        match blend {
            BlendMode::SourceOver => pixel::blend_row_opacity(dst, source, opacity),
            BlendMode::Copy => pixel::copy_row(dst, source, opacity),
        }
    }

    /// Draws an image with one image pixel on one surface pixel, its top left
    /// corner at the logical point `x`, `y`. The scale does not resize it, see
    /// [`Canvas::draw_image`] for that.
    pub fn blit(&mut self, image: &Image<'_>, x: f32, y: f32) {
        self.blit_opacity(image, x, y, 255);
    }

    /// Like [`Canvas::blit`], faded to `opacity / 255`.
    pub fn blit_opacity(&mut self, image: &Image<'_>, x: f32, y: f32, opacity: u8) {
        if let Some((ox, oy)) = self.origin(x, y) {
            self.blit_at(image, ox, oy, opacity);
        }
    }

    fn blit_at(&mut self, image: &Image<'_>, ox: i32, oy: i32, opacity: u8) {
        let area = Rect::new(ox, oy, image.width(), image.height()).intersect(self.state.clip);
        for y in area.y..area.bottom() {
            let from = (area.x - ox) as usize;
            let source = &image.row(y - oy)[from..from + area.w as usize];
            Self::composite(
                self.data,
                self.stride,
                self.state.blend,
                area,
                y,
                source,
                opacity,
            );
        }
    }

    /// Like [`Canvas::blit`] after turning the image in quarter turns.
    pub fn blit_rotated(&mut self, image: &Image<'_>, x: f32, y: f32, rotation: Rotation) {
        let Some((ox, oy)) = self.origin(x, y) else {
            return;
        };
        let (w, h) = rotation.size(image.width(), image.height());
        let area = Rect::new(ox, oy, w, h).intersect(self.state.clip);
        if area.is_empty() {
            return;
        }
        self.scratch.resize(area.w as usize, 0);
        for y in area.y..area.bottom() {
            image.rotated_row(rotation, area.x - ox, y - oy, &mut self.scratch);
            Self::composite(
                self.data,
                self.stride,
                self.state.blend,
                area,
                y,
                &self.scratch,
                255,
            );
        }
    }

    /// Draws an image resized to fill `dst`. The edges of `dst` are rounded to
    /// whole pixels.
    pub fn draw_image(&mut self, image: &Image<'_>, dst: impl Into<RectF>) {
        self.draw_image_opacity(image, dst, 255);
    }

    /// Like [`Canvas::draw_image`], faded to `opacity / 255`.
    pub fn draw_image_opacity(&mut self, image: &Image<'_>, dst: impl Into<RectF>, opacity: u8) {
        let d = snap(self.state.transform.rect(dst.into())).round();
        let area = d.intersect(self.state.clip);
        if area.is_empty() || image.is_empty() || opacity == 0 {
            return;
        }
        if d.w == image.width() && d.h == image.height() {
            self.blit_at(image, d.x, d.y, opacity);
            return;
        }
        let columns = area.x - d.x..area.right() - d.x;
        let mut sampler = Resampler::new(image, d.w, d.h, columns);
        self.scratch.resize(area.w as usize, 0);
        for y in area.y..area.bottom() {
            sampler.row(image, y - d.y, &mut self.scratch);
            Self::composite(
                self.data,
                self.stride,
                self.state.blend,
                area,
                y,
                &self.scratch,
                opacity,
            );
        }
    }

    /// Paints a colour through a coverage mask, one mask byte on one surface
    /// pixel, with the top left corner at the logical point `x`, `y`. This is
    /// how text is drawn: render the glyphs at the size times
    /// [`Canvas::scale_factor`].
    pub fn draw_mask(&mut self, mask: &Mask<'_>, x: f32, y: f32, color: Color) {
        if let Some((ox, oy)) = self.origin(x, y) {
            self.draw_mask_device(mask, ox, oy, color);
        }
    }

    /// Like [`Canvas::draw_mask`] with the corner given in surface pixels, so
    /// that glyphs laid out on the pixel grid stay exactly there. Translation
    /// and scale do not apply, the clip does.
    pub fn draw_mask_device(&mut self, mask: &Mask<'_>, ox: i32, oy: i32, color: Color) {
        self.mask_pixel(mask, ox, oy, color.premultiplied());
    }

    /// The mask loop, with a premultiplied colour.
    fn mask_pixel(&mut self, mask: &Mask<'_>, ox: i32, oy: i32, color: u32) {
        let area = Rect::new(ox, oy, mask.width(), mask.height()).intersect(self.state.clip);
        if area.is_empty() {
            return;
        }
        let mut painter = self.painter(Shader::Solid(color));
        for y in area.y..area.bottom() {
            let from = (area.x - ox) as usize;
            painter.mask(y, area.x, &mask.row(y - oy)[from..from + area.w as usize]);
        }
    }
}

/// Text from `fe-font` draws straight onto a canvas. Positions are surface
/// pixels as in [`Canvas::draw_mask_device`]: the clip and the blend mode
/// apply, translation and scale do not.
impl fe_font::MaskTarget for Canvas<'_> {
    fn mask(&mut self, x: i32, y: i32, w: u32, h: u32, stride: usize, coverage: &[u8], color: u32) {
        let (Ok(w), Ok(h)) = (i32::try_from(w), i32::try_from(h)) else {
            return;
        };
        if let Some(mask) = Mask::new(coverage, w, h, stride) {
            self.mask_pixel(&mask, x, y, color);
        }
    }
}
