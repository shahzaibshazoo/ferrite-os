//! Recorded drawing command list, damage tracking, and software rasterizer.

use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;

use fe_font::{Align, Ellipsis, FontSet, GlyphCache, LayoutOptions, TextStyle, Wrap, layout_text};
use fe_gfx::{Color, Image, Point, Rect, RectF, Region, Shadow, ShadowCache, Surface};
use fe_theme::{draw_app_icon, draw_icon, scaled};

use crate::geom::{ceil_f32, scale_rect};

/// A single drawing operation recorded during [`crate::App::update`].
#[derive(Clone, Debug, PartialEq)]
pub enum PaintCmd {
    /// Clears the clipped region with a solid color.
    Clear {
        /// Fill color.
        color: Color,
    },
    /// Pushes a logical clipping rectangle intersected with the current clip.
    PushClip {
        /// Logical clip bounds.
        rect: RectF,
    },
    /// Restores the clip rectangle saved by the matching [`PaintCmd::PushClip`].
    PopClip,
    /// Fills an axis-aligned rectangle.
    FillRect {
        /// Logical rectangle.
        rect: RectF,
        /// Fill color.
        color: Color,
    },
    /// Strokes the inside border of a rectangle.
    StrokeRect {
        /// Logical rectangle.
        rect: RectF,
        /// Stroke width in logical pixels.
        width: f32,
        /// Stroke color.
        color: Color,
    },
    /// Fills a rounded rectangle.
    FillRoundRect {
        /// Logical rectangle.
        rect: RectF,
        /// Corner radius in logical pixels.
        radius: f32,
        /// Fill color.
        color: Color,
    },
    /// Strokes the inside border of a rounded rectangle.
    StrokeRoundRect {
        /// Logical rectangle.
        rect: RectF,
        /// Corner radius in logical pixels.
        radius: f32,
        /// Stroke width in logical pixels.
        width: f32,
        /// Stroke color.
        color: Color,
    },
    /// Fills a circle.
    FillCircle {
        /// Center in logical coordinates.
        center: Point,
        /// Radius in logical pixels.
        radius: f32,
        /// Fill color.
        color: Color,
    },
    /// Strokes a circle outline.
    StrokeCircle {
        /// Center in logical coordinates.
        center: Point,
        /// Radius in logical pixels.
        radius: f32,
        /// Stroke width in logical pixels.
        width: f32,
        /// Stroke color.
        color: Color,
    },
    /// Draws a crisp horizontal 1-pixel line.
    HLine {
        /// Left coordinate.
        x: f32,
        /// Vertical coordinate.
        y: f32,
        /// Length in logical pixels.
        length: f32,
        /// Line color.
        color: Color,
    },
    /// Draws a crisp vertical 1-pixel line.
    VLine {
        /// Horizontal coordinate.
        x: f32,
        /// Top coordinate.
        y: f32,
        /// Length in logical pixels.
        length: f32,
        /// Line color.
        color: Color,
    },
    /// Draws an anti-aliased line segment.
    Line {
        /// Start point.
        from: Point,
        /// End point.
        to: Point,
        /// Stroke width.
        width: f32,
        /// Line color.
        color: Color,
    },
    /// Draws a soft elevation shadow around a rounded rectangle.
    Shadow {
        /// Logical rectangle casting the shadow.
        rect: RectF,
        /// Corner radius.
        radius: f32,
        /// Shadow parameters from the active theme.
        shadow: Shadow,
    },
    /// Draws a keyboard focus ring around a control.
    FocusRing {
        /// Control bounding rectangle.
        rect: RectF,
        /// Control corner radius.
        radius: f32,
        /// Ring thickness in logical pixels.
        width: f32,
        /// Distance between control and ring in logical pixels.
        gap: f32,
        /// Ring color.
        color: Color,
    },
    /// Draws laid-out UTF-8 text.
    Text {
        /// Top-left logical origin.
        pos: Point,
        /// Text content.
        text: String,
        /// Unscaled logical text style.
        style: TextStyle,
        /// Optional maximum logical width for wrapping or ellipsis.
        max_width: Option<f32>,
        /// Ellipsis truncation behavior.
        ellipsis: Ellipsis,
        /// Horizontal alignment inside `max_width`.
        align: Align,
        /// Wrapping behavior.
        wrap: Wrap,
    },
    /// Draws a named line icon from `fe-theme`.
    Icon {
        /// Icon name registered in `fe-theme`.
        name: String,
        /// Logical target rectangle.
        rect: RectF,
        /// Stroke color.
        color: Color,
    },
    /// Draws a named application icon from `fe-theme`.
    AppIcon {
        /// Application icon name registered in `fe-theme`.
        name: String,
        /// Logical target rectangle.
        rect: RectF,
    },
    /// Draws a premultiplied `0xAARRGGBB` pixel buffer scaled to `rect`.
    Image {
        /// Logical destination rectangle.
        rect: RectF,
        /// Source image width in pixels.
        width: u32,
        /// Source image height in pixels.
        height: u32,
        /// Premultiplied `0xAARRGGBB` pixels (`width * height`).
        pixels: Arc<[u32]>,
    },
}

impl PaintCmd {
    /// Returns a copy of this command shifted by `(dx, dy)` in logical pixels.
    pub fn translated(&self, dx: f32, dy: f32) -> PaintCmd {
        let shift_rect = |r: RectF| RectF::new(r.x + dx, r.y + dy, r.w, r.h);
        let shift_pt = |pt: Point| Point::new(pt.x + dx, pt.y + dy);
        match self {
            PaintCmd::Clear { color } => PaintCmd::Clear { color: *color },
            PaintCmd::PushClip { rect } => PaintCmd::PushClip {
                rect: shift_rect(*rect),
            },
            PaintCmd::PopClip => PaintCmd::PopClip,
            PaintCmd::FillRect { rect, color } => PaintCmd::FillRect {
                rect: shift_rect(*rect),
                color: *color,
            },
            PaintCmd::StrokeRect { rect, width, color } => PaintCmd::StrokeRect {
                rect: shift_rect(*rect),
                width: *width,
                color: *color,
            },
            PaintCmd::FillRoundRect {
                rect,
                radius,
                color,
            } => PaintCmd::FillRoundRect {
                rect: shift_rect(*rect),
                radius: *radius,
                color: *color,
            },
            PaintCmd::StrokeRoundRect {
                rect,
                radius,
                width,
                color,
            } => PaintCmd::StrokeRoundRect {
                rect: shift_rect(*rect),
                radius: *radius,
                width: *width,
                color: *color,
            },
            PaintCmd::FillCircle {
                center,
                radius,
                color,
            } => PaintCmd::FillCircle {
                center: shift_pt(*center),
                radius: *radius,
                color: *color,
            },
            PaintCmd::StrokeCircle {
                center,
                radius,
                width,
                color,
            } => PaintCmd::StrokeCircle {
                center: shift_pt(*center),
                radius: *radius,
                width: *width,
                color: *color,
            },
            PaintCmd::HLine {
                x,
                y,
                length,
                color,
            } => PaintCmd::HLine {
                x: *x + dx,
                y: *y + dy,
                length: *length,
                color: *color,
            },
            PaintCmd::VLine {
                x,
                y,
                length,
                color,
            } => PaintCmd::VLine {
                x: *x + dx,
                y: *y + dy,
                length: *length,
                color: *color,
            },
            PaintCmd::Line {
                from,
                to,
                width,
                color,
            } => PaintCmd::Line {
                from: shift_pt(*from),
                to: shift_pt(*to),
                width: *width,
                color: *color,
            },
            PaintCmd::Shadow {
                rect,
                radius,
                shadow,
            } => PaintCmd::Shadow {
                rect: shift_rect(*rect),
                radius: *radius,
                shadow: *shadow,
            },
            PaintCmd::FocusRing {
                rect,
                radius,
                width,
                gap,
                color,
            } => PaintCmd::FocusRing {
                rect: shift_rect(*rect),
                radius: *radius,
                width: *width,
                gap: *gap,
                color: *color,
            },
            PaintCmd::Text {
                pos,
                text,
                style,
                max_width,
                ellipsis,
                align,
                wrap,
            } => PaintCmd::Text {
                pos: shift_pt(*pos),
                text: text.clone(),
                style: *style,
                max_width: *max_width,
                ellipsis: *ellipsis,
                align: *align,
                wrap: *wrap,
            },
            PaintCmd::Icon { name, rect, color } => PaintCmd::Icon {
                name: name.clone(),
                rect: shift_rect(*rect),
                color: *color,
            },
            PaintCmd::AppIcon { name, rect } => PaintCmd::AppIcon {
                name: name.clone(),
                rect: shift_rect(*rect),
            },
            PaintCmd::Image {
                rect,
                width,
                height,
                pixels,
            } => PaintCmd::Image {
                rect: shift_rect(*rect),
                width: *width,
                height: *height,
                pixels: Arc::clone(pixels),
            },
        }
    }

    /// Conservative logical bounding box of this command for damage calculation.
    pub fn bounds(&self) -> Option<RectF> {
        match self {
            PaintCmd::Clear { .. } => None,
            PaintCmd::PushClip { .. } | PaintCmd::PopClip => None,
            PaintCmd::FillRect { rect, .. } | PaintCmd::Image { rect, .. } => Some(*rect),
            PaintCmd::StrokeRect { rect, .. }
            | PaintCmd::FillRoundRect { rect, .. }
            | PaintCmd::StrokeRoundRect { rect, .. }
            | PaintCmd::Icon { rect, .. }
            | PaintCmd::AppIcon { rect, .. } => Some(rect.inset(-1.0)),
            PaintCmd::FillCircle { center, radius, .. } => {
                let r = *radius + 1.0;
                Some(RectF::new(center.x - r, center.y - r, r * 2.0, r * 2.0))
            }
            PaintCmd::StrokeCircle {
                center,
                radius,
                width,
                ..
            } => {
                let r = *radius + *width * 0.5 + 1.0;
                Some(RectF::new(center.x - r, center.y - r, r * 2.0, r * 2.0))
            }
            PaintCmd::HLine { x, y, length, .. } => {
                Some(RectF::new(*x, *y - 1.0, length.max(0.0), 3.0))
            }
            PaintCmd::VLine { x, y, length, .. } => {
                Some(RectF::new(*x - 1.0, *y, 3.0, length.max(0.0)))
            }
            PaintCmd::Line {
                from, to, width, ..
            } => {
                let pad = width.max(1.0) + 1.0;
                Some(RectF::from_edges(
                    from.x.min(to.x) - pad,
                    from.y.min(to.y) - pad,
                    from.x.max(to.x) + pad,
                    from.y.max(to.y) + pad,
                ))
            }
            PaintCmd::Shadow { rect, shadow, .. } => {
                let expand = shadow.blur + shadow.spread.max(0.0) + 2.0;
                Some(RectF::new(
                    rect.x + shadow.dx - expand,
                    rect.y + shadow.dy - expand,
                    rect.w + expand * 2.0,
                    rect.h + expand * 2.0,
                ))
            }
            PaintCmd::FocusRing {
                rect, width, gap, ..
            } => {
                let pad = *gap + *width + 1.0;
                Some(rect.inset(-pad))
            }
            PaintCmd::Text {
                pos,
                text,
                style,
                max_width,
                ellipsis,
                wrap,
                ..
            } => Some(estimate_text_bounds(
                *pos, text, *style, *max_width, *wrap, *ellipsis,
            )),
        }
    }
}

fn estimate_text_bounds(
    pos: Point,
    text: &str,
    style: TextStyle,
    max_width: Option<f32>,
    wrap: Wrap,
    ellipsis: Ellipsis,
) -> RectF {
    let size = if style.size.is_finite() && style.size > 0.0 {
        style.size
    } else {
        13.0
    };
    let char_w = size * 1.15;
    let tab_w = size * 4.0;
    let space_w = size * 0.5;
    let wrap_width = if wrap == Wrap::Word { max_width } else { None };

    let mut total_lines = 0usize;
    let mut max_line_w = 0.0_f32;

    for hard_line in text.split('\n') {
        let mut hard_w = 0.0_f32;
        for ch in hard_line.chars() {
            hard_w += if ch == '\t' {
                tab_w
            } else if ch.is_whitespace() {
                space_w
            } else {
                char_w
            };
        }
        max_line_w = max_line_w.max(hard_w);

        let vis_lines = match wrap_width {
            Some(mw) if mw > 0.0 && mw.is_finite() => {
                let eff_mw = mw.max(char_w);
                let max_chars = hard_line.chars().count().max(1);
                let mut lines = 1usize;
                let mut cur_w = 0.0_f32;
                let mut word_w = 0.0_f32;
                let flush_word = |ww: f32, cur: &mut f32, cnt: &mut usize| {
                    if ww <= 0.0 {
                        return;
                    }
                    if *cur > 0.0 && *cur + ww > eff_mw {
                        *cnt = cnt.saturating_add(1);
                        *cur = 0.0;
                    }
                    if ww > eff_mw {
                        let spans = (ceil_f32(ww / eff_mw) as usize).clamp(1, max_chars);
                        *cnt = cnt.saturating_add(spans - 1);
                        *cur = (ww - (spans - 1) as f32 * eff_mw).max(0.0);
                    } else {
                        *cur += ww;
                    }
                };
                for ch in hard_line.chars() {
                    if ch.is_whitespace() {
                        flush_word(word_w, &mut cur_w, &mut lines);
                        word_w = 0.0;
                        cur_w += if ch == '\t' { tab_w } else { space_w };
                    } else {
                        word_w += char_w;
                    }
                }
                flush_word(word_w, &mut cur_w, &mut lines);
                if lines > 1 {
                    lines.saturating_add(1)
                } else {
                    1
                }
            }
            Some(_) => hard_line.chars().count().max(1),
            None => 1,
        };
        total_lines = total_lines.saturating_add(vis_lines);
    }

    let total_lines = total_lines.max(1);
    let est_w = match max_width {
        Some(mw)
            if mw.is_finite() && mw > 0.0 && (wrap == Wrap::Word || ellipsis != Ellipsis::None) =>
        {
            mw.max(size * 1.5)
        }
        Some(mw) if mw.is_finite() && mw > 0.0 => mw.max(max_line_w),
        _ if wrap == Wrap::Word || ellipsis != Ellipsis::None => max_line_w.max(size * 1.5),
        _ => max_line_w,
    };
    let est_h = (total_lines as f32 * size * 1.65).max(size * 2.0);
    RectF::new(pos.x - 2.0, pos.y - 2.0, est_w + 4.0, est_h + 4.0)
}

/// Ordered list of recorded drawing commands for a single frame.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PaintList {
    cmds: Vec<PaintCmd>,
}

impl PaintList {
    /// Creates an empty command list.
    pub const fn new() -> PaintList {
        PaintList { cmds: Vec::new() }
    }

    /// Removes all recorded commands.
    pub fn clear(&mut self) {
        self.cmds.clear();
    }

    /// Appends one command.
    pub fn push(&mut self, cmd: PaintCmd) {
        self.cmds.push(cmd);
    }

    /// Returns all recorded commands in draw order.
    pub fn commands(&self) -> &[PaintCmd] {
        &self.cmds
    }

    /// Number of recorded commands.
    pub fn len(&self) -> usize {
        self.cmds.len()
    }

    /// True when no commands are recorded.
    pub fn is_empty(&self) -> bool {
        self.cmds.is_empty()
    }

    /// Appends all commands from `other` in order.
    pub fn extend_from_list(&mut self, other: &PaintList) {
        self.cmds.extend(other.cmds.iter().cloned());
    }

    /// Returns a new command list with every command shifted by `(dx, dy)`.
    pub fn translated(&self, dx: f32, dy: f32) -> PaintList {
        PaintList {
            cmds: self.cmds.iter().map(|c| c.translated(dx, dy)).collect(),
        }
    }
}

/// High-level drawing handle passed to widgets and custom [`crate::Ui::canvas`] callbacks.
pub struct Painter<'a> {
    list: &'a mut PaintList,
    clip: RectF,
}

impl<'a> Painter<'a> {
    /// Creates a painter appending to `list` within `clip`.
    pub fn new(list: &'a mut PaintList, clip: RectF) -> Painter<'a> {
        Painter { list, clip }
    }

    /// Current logical clip rectangle.
    pub fn clip_rect(&self) -> RectF {
        self.clip
    }

    /// Records a raw [`PaintCmd`].
    pub fn push(&mut self, cmd: PaintCmd) {
        self.list.push(cmd);
    }

    /// Clears the clip region with `color`.
    pub fn clear(&mut self, color: Color) {
        self.list.push(PaintCmd::Clear { color });
    }

    /// Fills a rectangle.
    pub fn fill_rect(&mut self, rect: RectF, color: Color) {
        self.list.push(PaintCmd::FillRect { rect, color });
    }

    /// Strokes a rectangle inside its edges.
    pub fn stroke_rect(&mut self, rect: RectF, width: f32, color: Color) {
        self.list.push(PaintCmd::StrokeRect { rect, width, color });
    }

    /// Fills a rounded rectangle.
    pub fn fill_round_rect(&mut self, rect: RectF, radius: f32, color: Color) {
        self.list.push(PaintCmd::FillRoundRect {
            rect,
            radius,
            color,
        });
    }

    /// Strokes a rounded rectangle inside its edges.
    pub fn stroke_round_rect(&mut self, rect: RectF, radius: f32, width: f32, color: Color) {
        self.list.push(PaintCmd::StrokeRoundRect {
            rect,
            radius,
            width,
            color,
        });
    }

    /// Fills a circle.
    pub fn fill_circle(&mut self, center: Point, radius: f32, color: Color) {
        self.list.push(PaintCmd::FillCircle {
            center,
            radius,
            color,
        });
    }

    /// Strokes a circle outline.
    pub fn stroke_circle(&mut self, center: Point, radius: f32, width: f32, color: Color) {
        self.list.push(PaintCmd::StrokeCircle {
            center,
            radius,
            width,
            color,
        });
    }

    /// Draws a crisp 1-pixel horizontal line.
    pub fn hline(&mut self, x: f32, y: f32, length: f32, color: Color) {
        self.list.push(PaintCmd::HLine {
            x,
            y,
            length,
            color,
        });
    }

    /// Draws a crisp 1-pixel vertical line.
    pub fn vline(&mut self, x: f32, y: f32, length: f32, color: Color) {
        self.list.push(PaintCmd::VLine {
            x,
            y,
            length,
            color,
        });
    }

    /// Draws a line segment between two logical points.
    pub fn line(&mut self, from: Point, to: Point, width: f32, color: Color) {
        self.list.push(PaintCmd::Line {
            from,
            to,
            width,
            color,
        });
    }

    /// Draws a soft drop shadow under a floating surface.
    pub fn shadow(&mut self, rect: RectF, radius: f32, shadow: Shadow) {
        self.list.push(PaintCmd::Shadow {
            rect,
            radius,
            shadow,
        });
    }

    /// Draws a keyboard focus ring around `rect`.
    pub fn focus_ring(&mut self, rect: RectF, radius: f32, width: f32, gap: f32, color: Color) {
        self.list.push(PaintCmd::FocusRing {
            rect,
            radius,
            width,
            gap,
            color,
        });
    }

    /// Draws single-line or truncated text using `style`.
    pub fn text(&mut self, pos: Point, text: impl Into<String>, style: TextStyle) {
        self.list.push(PaintCmd::Text {
            pos,
            text: text.into(),
            style,
            max_width: None,
            ellipsis: Ellipsis::None,
            align: Align::Left,
            wrap: Wrap::None,
        });
    }

    /// Draws text with explicit layout options (max width, alignment, wrap, and ellipsis).
    pub fn text_layout(
        &mut self,
        pos: Point,
        text: impl Into<String>,
        style: TextStyle,
        options: &LayoutOptions,
    ) {
        self.list.push(PaintCmd::Text {
            pos,
            text: text.into(),
            style,
            max_width: options.max_width,
            ellipsis: options.ellipsis,
            align: options.align,
            wrap: options.wrap,
        });
    }

    /// Draws a named line icon from `fe-theme`.
    pub fn icon(&mut self, name: impl Into<String>, rect: RectF, color: Color) {
        self.list.push(PaintCmd::Icon {
            name: name.into(),
            rect,
            color,
        });
    }

    /// Draws a named application icon from `fe-theme`.
    pub fn app_icon(&mut self, name: impl Into<String>, rect: RectF) {
        self.list.push(PaintCmd::AppIcon {
            name: name.into(),
            rect,
        });
    }

    /// Draws a premultiplied `fe-image::Image` into `rect`.
    pub fn image(&mut self, rect: RectF, image: &fe_image::Image) {
        self.list.push(PaintCmd::Image {
            rect,
            width: image.width,
            height: image.height,
            pixels: Arc::from(image.pixels.as_slice()),
        });
    }

    /// Draws with a tighter clip rectangle intersected with the active clip.
    pub fn with_clip<R>(&mut self, rect: RectF, f: impl FnOnce(&mut Painter<'_>) -> R) -> R {
        let next = self.clip.intersect(rect);
        self.list.push(PaintCmd::PushClip { rect: next });
        let mut child = Painter {
            list: self.list,
            clip: next,
        };
        let out = f(&mut child);
        self.list.push(PaintCmd::PopClip);
        out
    }
}

/// Compares consecutive frame [`PaintList`]s to compute minimal damaged pixel regions.
#[derive(Clone, Debug, Default)]
pub struct DamageTracker {
    previous: PaintList,
    last_size: (i32, i32),
    last_scale_bits: u32,
}

impl DamageTracker {
    /// Creates a new tracker whose first frame will be treated as fully damaged.
    pub fn new() -> DamageTracker {
        DamageTracker::default()
    }

    /// Resets cached state so the next frame redraws the entire surface.
    pub fn invalidate(&mut self) {
        self.previous.clear();
        self.last_size = (0, 0);
        self.last_scale_bits = 0;
    }

    /// Computes damaged device-pixel rectangles between the previous frame and `current`.
    pub fn diff(
        &mut self,
        current: &PaintList,
        surface_w: i32,
        surface_h: i32,
        scale: f32,
        force_full: bool,
    ) -> Region {
        let full = Rect::from_size(surface_w.max(0), surface_h.max(0));
        let mut region = Region::new();
        let scale_bits = scale.to_bits();
        if force_full
            || self.last_size != (surface_w, surface_h)
            || self.last_scale_bits != scale_bits
        {
            self.previous = current.clone();
            self.last_size = (surface_w, surface_h);
            self.last_scale_bits = scale_bits;
            region.add(full);
            return region;
        }

        if self.previous == *current {
            return region;
        }

        let prev_cmds = self.previous.commands();
        let curr_cmds = current.commands();
        let mut prefix = 0;
        while prefix < prev_cmds.len()
            && prefix < curr_cmds.len()
            && prev_cmds[prefix] == curr_cmds[prefix]
        {
            prefix += 1;
        }

        let mut prev_tail = prev_cmds.len();
        let mut curr_tail = curr_cmds.len();
        while prev_tail > prefix
            && curr_tail > prefix
            && prev_cmds[prev_tail - 1] == curr_cmds[curr_tail - 1]
        {
            prev_tail -= 1;
            curr_tail -= 1;
        }

        let base_stack = clip_stack_at(&curr_cmds[..prefix]);
        let mut add_slice = |cmds: &[PaintCmd], mut stack: Vec<RectF>| -> Option<Vec<RectF>> {
            for cmd in cmds {
                match cmd {
                    PaintCmd::Clear { .. } => return None,
                    PaintCmd::PushClip { rect } => {
                        let next = match stack.last() {
                            Some(prev) => prev.intersect(*rect),
                            None => *rect,
                        };
                        stack.push(next);
                    }
                    PaintCmd::PopClip => {
                        stack.pop()?;
                    }
                    other => {
                        if let Some(bounds) = other.bounds() {
                            let clipped = match stack.last().copied() {
                                Some(clip) => bounds.intersect(clip),
                                None => bounds,
                            };
                            if !clipped.is_empty() {
                                region.add(scale_rect(clipped, scale));
                            }
                        }
                    }
                }
            }
            Some(stack)
        };

        let prev_after = add_slice(&prev_cmds[prefix..prev_tail], base_stack.clone());
        let curr_after = add_slice(&curr_cmds[prefix..curr_tail], base_stack);
        let needs_full = match (prev_after, curr_after) {
            (Some(a), Some(b)) => a != b,
            _ => true,
        };
        if needs_full {
            region.clear();
            region.add(full);
        } else {
            region.clip(full);
        }

        self.previous = current.clone();
        region
    }
}

fn clip_stack_at(prefix: &[PaintCmd]) -> Vec<RectF> {
    let mut stack: Vec<RectF> = Vec::new();
    for cmd in prefix {
        match cmd {
            PaintCmd::PushClip { rect } => {
                let next = match stack.last() {
                    Some(prev) => prev.intersect(*rect),
                    None => *rect,
                };
                stack.push(next);
            }
            PaintCmd::PopClip => {
                stack.pop();
            }
            _ => {}
        }
    }
    stack
}

/// Rasterizes `list` onto `surface` at display `scale`, optionally restricted to `damage`.
pub fn render_paint_list(
    list: &PaintList,
    surface: &mut Surface<'_>,
    scale: f32,
    damage: Option<&Region>,
    fonts: &FontSet,
    glyphs: &mut GlyphCache,
    shadows: &mut ShadowCache,
) {
    let scale = if scale > 0.0 && scale.is_finite() {
        scale
    } else {
        1.0
    };
    let bounds = surface.bounds();
    if bounds.is_empty() {
        return;
    }

    match damage {
        Some(region) => {
            if region.is_empty() {
                return;
            }
            for &clip in region.rects() {
                let clipped = clip.intersect(bounds);
                if !clipped.is_empty() {
                    rasterize_pass(list, surface, scale, clipped, fonts, glyphs, shadows);
                }
            }
        }
        None => {
            rasterize_pass(list, surface, scale, bounds, fonts, glyphs, shadows);
        }
    }
}

fn rasterize_pass(
    list: &PaintList,
    surface: &mut Surface<'_>,
    scale: f32,
    device_clip: Rect,
    fonts: &FontSet,
    glyphs: &mut GlyphCache,
    shadows: &mut ShadowCache,
) {
    let mut canvas = surface.canvas();
    canvas.clip_device(device_clip);
    canvas.scale(scale);
    let mut clip_depth = 0usize;
    let mut dev_clips: Vec<Rect> = Vec::with_capacity(8);
    dev_clips.push(device_clip);

    for cmd in list.commands() {
        match cmd {
            PaintCmd::Clear { color } => {
                canvas.clear(*color);
                continue;
            }
            PaintCmd::PushClip { rect } => {
                canvas.save();
                canvas.clip_rect(*rect);
                let top = dev_clips.last().copied().unwrap_or(device_clip);
                let next = top.intersect(scale_rect(*rect, scale));
                dev_clips.push(next);
                clip_depth += 1;
                continue;
            }
            PaintCmd::PopClip => {
                if clip_depth > 0 {
                    canvas.restore();
                    clip_depth -= 1;
                    if dev_clips.len() > 1 {
                        dev_clips.pop();
                    }
                }
                continue;
            }
            _ => {
                let active = dev_clips.last().copied().unwrap_or(device_clip);
                if active.is_empty() {
                    continue;
                }
                if let Some(bounds) = cmd.bounds() {
                    let r = scale_rect(bounds, scale);
                    let padded = Rect::new(
                        r.x.saturating_sub(2),
                        r.y.saturating_sub(2),
                        r.w.saturating_add(4),
                        r.h.saturating_add(4),
                    );
                    if padded.intersect(active).is_empty() {
                        continue;
                    }
                }
            }
        }
        match cmd {
            PaintCmd::Clear { .. } | PaintCmd::PushClip { .. } | PaintCmd::PopClip => {}
            PaintCmd::FillRect { rect, color } => {
                canvas.fill_rect(*rect, *color);
            }
            PaintCmd::StrokeRect { rect, width, color } => {
                canvas.stroke_rect(*rect, *width, *color);
            }
            PaintCmd::FillRoundRect {
                rect,
                radius,
                color,
            } => {
                canvas.fill_round_rect(*rect, *radius, *color);
            }
            PaintCmd::StrokeRoundRect {
                rect,
                radius,
                width,
                color,
            } => {
                canvas.stroke_round_rect(*rect, *radius, *width, *color);
            }
            PaintCmd::FillCircle {
                center,
                radius,
                color,
            } => {
                canvas.fill_circle(center.x, center.y, *radius, *color);
            }
            PaintCmd::StrokeCircle {
                center,
                radius,
                width,
                color,
            } => {
                canvas.stroke_circle(center.x, center.y, *radius, *width, *color);
            }
            PaintCmd::HLine {
                x,
                y,
                length,
                color,
            } => {
                canvas.hline(*x, *y, *length, *color);
            }
            PaintCmd::VLine {
                x,
                y,
                length,
                color,
            } => {
                canvas.vline(*x, *y, *length, *color);
            }
            PaintCmd::Line {
                from,
                to,
                width,
                color,
            } => {
                canvas.line(from.x, from.y, to.x, to.y, *width, *color);
            }
            PaintCmd::Shadow {
                rect,
                radius,
                shadow,
            } => {
                canvas.shadow(*rect, *radius, shadow, shadows);
            }
            PaintCmd::FocusRing {
                rect,
                radius,
                width,
                gap,
                color,
            } => {
                let outer = rect.inset(-(*gap + *width));
                canvas.stroke_round_rect(outer, *radius + *gap, *width, *color);
            }
            PaintCmd::Text {
                pos,
                text,
                style,
                max_width,
                ellipsis,
                align,
                wrap,
            } => {
                let device_pos = canvas.to_device(pos.x, pos.y);
                let opts = LayoutOptions {
                    max_width: max_width.map(|w| w * scale),
                    ellipsis: *ellipsis,
                    align: *align,
                    wrap: *wrap,
                    ..LayoutOptions::default()
                };
                let layout = layout_text(fonts, text, scaled(*style, scale), &opts);
                layout.draw(
                    fonts,
                    glyphs,
                    device_pos.x,
                    device_pos.y as i32,
                    &mut canvas,
                );
            }
            PaintCmd::Icon { name, rect, color } => {
                draw_icon(&mut canvas, name, *rect, *color);
            }
            PaintCmd::AppIcon { name, rect } => {
                draw_app_icon(&mut canvas, name, *rect);
            }
            PaintCmd::Image {
                rect,
                width,
                height,
                pixels,
            } => {
                if let Some(img) =
                    Image::new(pixels, *width as i32, *height as i32, *width as usize)
                {
                    canvas.draw_image(&img, *rect);
                }
            }
        }
    }

    while clip_depth > 0 {
        canvas.restore();
        clip_depth -= 1;
    }
}
