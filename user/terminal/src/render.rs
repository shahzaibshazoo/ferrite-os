//! Fast incremental per-row terminal grid renderer with gapless box drawing,
//! antialiased synthetic italics, 256/true colors, and pixel-snapped scaling.

use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use core::ops::Range;

use fe_font::{CellMetrics, CellStyle, FontSet, GlyphCache, MaskTarget, Weight};
use fe_gfx::{Color, Rect, RectF, Surface};
use fe_term::{Attrs, CursorShape, CursorView, Match, Palette, Rgb, Terminal, Underline};
use fe_ui::{PaintCmd, Painter};

use crate::config::round_i32;
use crate::links::DetectedLink;

/// Pixel-snapped terminal grid geometry computed from viewport bounds, font size, and display scale.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CellGeometry {
    /// Physical cell metrics in device pixels.
    pub metrics: CellMetrics,
    /// Font size in physical pixels (`font_pt * scale`).
    pub font_px: f32,
    /// Display scale factor (e.g. `1.0`, `1.5`, `2.0`).
    pub scale: f32,
    /// Number of visible terminal rows.
    pub rows: usize,
    /// Number of visible terminal columns.
    pub cols: usize,
    /// Integer device-pixel X origin of the terminal grid.
    pub origin_x_px: i32,
    /// Integer device-pixel Y origin of the terminal grid.
    pub origin_y_px: i32,
    /// Logical cell width (`metrics.width / scale`).
    pub cell_w_logical: f32,
    /// Logical cell height (`metrics.height / scale`).
    pub cell_h_logical: f32,
}

impl CellGeometry {
    /// Computes exact pixel-aligned cell geometry for a viewport rectangle.
    pub fn compute(fonts: &FontSet, viewport: RectF, font_pt: f32, scale: f32) -> CellGeometry {
        let scale = if scale.is_finite() && scale > 0.0 {
            scale
        } else {
            1.0
        };
        let font_px = (font_pt * scale).clamp(8.0, 96.0);
        let metrics = fonts.cell_metrics(font_px);
        let cell_w = metrics.width.max(1);
        let cell_h = metrics.height.max(1);

        let origin_x_px = round_i32(viewport.x * scale);
        let origin_y_px = round_i32(viewport.y * scale);
        let avail_w_px = round_i32(viewport.w * scale).max(cell_w as i32) as u32;
        let avail_h_px = round_i32(viewport.h * scale).max(cell_h as i32) as u32;

        let cols = ((avail_w_px / cell_w) as usize).clamp(1, fe_term::MAX_COLS);
        let rows = ((avail_h_px / cell_h) as usize).clamp(1, fe_term::MAX_ROWS);

        CellGeometry {
            metrics,
            font_px,
            scale,
            rows,
            cols,
            origin_x_px,
            origin_y_px,
            cell_w_logical: cell_w as f32 / scale,
            cell_h_logical: cell_h as f32 / scale,
        }
    }

    /// Logical destination rectangle for row `row` that snaps 1:1 to physical pixels in `fe-gfx`.
    pub fn row_rect_logical(&self, row: usize) -> RectF {
        let inv = 1.0 / self.scale;
        let y_px = self.origin_y_px + (row as i32).saturating_mul(self.metrics.height as i32);
        let w_px = (self.cols as u32).saturating_mul(self.metrics.width);
        RectF::new(
            self.origin_x_px as f32 * inv,
            y_px as f32 * inv,
            w_px as f32 * inv,
            self.metrics.height as f32 * inv,
        )
    }

    /// Converts a logical pointer coordinate into a clamped `(row, col)` cell coordinate.
    pub fn point_to_cell(&self, x_logical: f32, y_logical: f32) -> (usize, usize) {
        let px = round_i32(x_logical * self.scale) - self.origin_x_px;
        let py = round_i32(y_logical * self.scale) - self.origin_y_px;
        let cw = self.metrics.width.max(1) as i32;
        let ch = self.metrics.height.max(1) as i32;
        let col = if px <= 0 { 0 } else { (px / cw) as usize };
        let row = if py <= 0 { 0 } else { (py / ch) as usize };
        (
            row.min(self.rows.saturating_sub(1)),
            col.min(self.cols.saturating_sub(1)),
        )
    }
}

/// Telemetry counters recorded by [`RowRenderer`] for verifying incremental damage performance.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RenderMetrics {
    /// Number of terminal rows rasterized during the most recent frame.
    pub last_frame_rows: usize,
    /// Cumulative terminal rows rasterized across all frames.
    pub total_rows_rendered: u64,
    /// Number of full-screen invalidations performed.
    pub full_invalidations: u64,
}

/// Per-frame overlay inputs that affect row appearance outside `fe-term`'s own cell damage.
pub struct OverlayInputs<'a> {
    /// Search matches across the terminal.
    pub search_matches: &'a [Match],
    /// Index of the active search match, if any.
    pub active_match: Option<usize>,
    /// Currently Ctrl-hovered clickable link, if any.
    pub hovered_link: Option<&'a DetectedLink>,
    /// True when the terminal window holds focus.
    pub window_focused: bool,
    /// True when the blink phase currently shows the cursor.
    pub cursor_blink_on: bool,
    /// Map bold ANSI 0..7 colors to bright 8..15.
    pub bold_is_bright: bool,
    /// Selection fill color.
    pub selection_color: Color,
    /// Search match highlight colors `(inactive, active)`.
    pub search_colors: (Color, Color),
    /// Link hover underline color.
    pub link_color: Color,
    /// Optional user preference cursor shape override (applied without injecting PTY bytes).
    pub cursor_shape_override: Option<CursorShape>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct RowOverlaySig {
    selection: Option<Range<usize>>,
    search_spans: Vec<(usize, usize, bool)>,
    hovered_link: Option<(usize, usize)>,
    cursor: Option<CursorSig>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CursorSig {
    col: usize,
    shape: CursorShape,
    wide: bool,
    focused: bool,
    visible: bool,
}

#[derive(Clone)]
struct CachedRow {
    pixels: Arc<[u32]>,
    width: u32,
    height: u32,
    sig: RowOverlaySig,
    valid: bool,
}

/// Incremental per-row software rasterizer backed by `fe-font::GlyphCache`.
pub struct RowRenderer {
    glyph_cache: GlyphCache,
    rows: Vec<CachedRow>,
    last_geom: Option<CellGeometry>,
    last_palette: Option<Palette>,
    last_reverse_screen: bool,
    last_bold_is_bright: bool,
    last_selection_argb: u32,
    last_search_argb: (u32, u32),
    last_link_argb: u32,
    metrics: RenderMetrics,
}

impl Default for RowRenderer {
    fn default() -> RowRenderer {
        RowRenderer::new()
    }
}

impl RowRenderer {
    /// Creates a new empty row renderer with a fresh glyph cache.
    pub fn new() -> RowRenderer {
        RowRenderer {
            glyph_cache: GlyphCache::default(),
            rows: Vec::new(),
            last_geom: None,
            last_palette: None,
            last_reverse_screen: false,
            last_bold_is_bright: true,
            last_selection_argb: 0,
            last_search_argb: (0, 0),
            last_link_argb: 0,
            metrics: RenderMetrics::default(),
        }
    }

    /// Marks every cached row invalid so the next frame redraws the entire grid.
    pub fn invalidate_all(&mut self) {
        for r in &mut self.rows {
            r.valid = false;
        }
        self.metrics.full_invalidations += 1;
    }

    /// Returns rendering telemetry counters.
    pub fn metrics(&self) -> RenderMetrics {
        self.metrics
    }

    /// Synchronizes damaged rows from `term` into the per-row pixel cache and emits `PaintCmd::Image`
    /// commands onto `painter`.
    pub fn paint(
        &mut self,
        painter: &mut Painter<'_>,
        fonts: &FontSet,
        term: &mut Terminal,
        geom: CellGeometry,
        overlays: &OverlayInputs<'_>,
    ) {
        let palette = term.palette().clone();
        let reverse_screen = term.modes().reverse_screen;
        let sel_argb = overlays.selection_color.premultiplied();
        let search_argb = (
            overlays.search_colors.0.premultiplied(),
            overlays.search_colors.1.premultiplied(),
        );
        let link_argb = overlays.link_color.premultiplied();

        let term_rows = term.rows();
        let term_cols = term.cols();
        let draw_rows = geom.rows.min(term_rows);
        let draw_cols = geom.cols.min(term_cols);
        let row_w_px = (draw_cols as u32).saturating_mul(geom.metrics.width.max(1));
        let row_h_px = geom.metrics.height.max(1);

        let full_dirty = self.last_geom != Some(geom)
            || self.last_palette.as_ref() != Some(&palette)
            || self.last_reverse_screen != reverse_screen
            || self.last_bold_is_bright != overlays.bold_is_bright
            || self.last_selection_argb != sel_argb
            || self.last_search_argb != search_argb
            || self.last_link_argb != link_argb
            || self.rows.len() != draw_rows;

        if full_dirty {
            self.last_geom = Some(geom);
            self.last_palette = Some(palette.clone());
            self.last_reverse_screen = reverse_screen;
            self.last_bold_is_bright = overlays.bold_is_bright;
            self.last_selection_argb = sel_argb;
            self.last_search_argb = search_argb;
            self.last_link_argb = link_argb;
            self.rows.clear();
            let empty_pixels: Arc<[u32]> = Arc::from(Vec::new());
            for _ in 0..draw_rows {
                self.rows.push(CachedRow {
                    pixels: Arc::clone(&empty_pixels),
                    width: 0,
                    height: 0,
                    sig: RowOverlaySig {
                        selection: None,
                        search_spans: Vec::new(),
                        hovered_link: None,
                        cursor: None,
                    },
                    valid: false,
                });
            }
            self.metrics.full_invalidations += 1;
        }

        // Consume fe-term's damage ranges.
        let damage_ranges = term.take_damage();
        let mut dirty_flags = vec![full_dirty; draw_rows];
        if !full_dirty {
            for range in damage_ranges {
                let start = range.start.min(draw_rows);
                let end = range.end.min(draw_rows);
                dirty_flags[start..end].fill(true);
            }
        }

        let cursor_view = term.cursor();
        let mut rendered_now = 0usize;

        for (row_idx, dirty_flag) in dirty_flags.iter().enumerate().take(draw_rows) {
            let sig = build_row_overlay_sig(term, row_idx, draw_cols, cursor_view, overlays);
            let need_redraw = *dirty_flag
                || !self.rows[row_idx].valid
                || self.rows[row_idx].width != row_w_px
                || self.rows[row_idx].height != row_h_px
                || self.rows[row_idx].sig != sig;

            if need_redraw {
                let pixels = rasterize_row(
                    &mut self.glyph_cache,
                    fonts,
                    term,
                    row_idx,
                    draw_cols,
                    &geom,
                    &palette,
                    reverse_screen,
                    overlays,
                    &sig,
                );
                self.rows[row_idx] = CachedRow {
                    pixels,
                    width: row_w_px,
                    height: row_h_px,
                    sig,
                    valid: true,
                };
                rendered_now += 1;
            }

            let dst = geom.row_rect_logical(row_idx);
            let cached = &self.rows[row_idx];
            if cached.width > 0 && cached.height > 0 {
                painter.push(PaintCmd::Image {
                    rect: dst,
                    width: cached.width,
                    height: cached.height,
                    pixels: Arc::clone(&cached.pixels),
                });
            }
        }

        self.metrics.last_frame_rows = rendered_now;
        self.metrics.total_rows_rendered = self
            .metrics
            .total_rows_rendered
            .saturating_add(rendered_now as u64);
    }
}

fn build_row_overlay_sig(
    term: &Terminal,
    row_idx: usize,
    cols: usize,
    cursor_view: Option<CursorView>,
    overlays: &OverlayInputs<'_>,
) -> RowOverlaySig {
    let selection = term.selected_columns(row_idx);
    let line_num = term.line_number(row_idx);

    let mut search_spans = Vec::new();
    for (idx, m) in overlays.search_matches.iter().enumerate() {
        if line_num < m.start.line || line_num > m.end.line {
            continue;
        }
        let start_col = if line_num == m.start.line {
            m.start.col
        } else {
            0
        };
        let end_col = if line_num == m.end.line {
            (m.end.col + 1).min(cols)
        } else {
            cols
        };
        if start_col < end_col {
            search_spans.push((start_col, end_col, overlays.active_match == Some(idx)));
        }
    }

    let hovered_link = overlays
        .hovered_link
        .filter(|l| l.row == row_idx)
        .map(|l| (l.start_col.min(cols), l.end_col.min(cols)));

    let cursor = cursor_view.filter(|c| c.row == row_idx).map(|c| {
        let visible = if overlays.window_focused {
            !c.blinking || overlays.cursor_blink_on
        } else {
            true
        };
        CursorSig {
            col: c.col,
            shape: overlays.cursor_shape_override.unwrap_or(c.shape),
            wide: c.wide,
            focused: overlays.window_focused,
            visible,
        }
    });

    RowOverlaySig {
        selection,
        search_spans,
        hovered_link,
        cursor,
    }
}

#[allow(clippy::too_many_arguments)]
fn rasterize_row(
    glyph_cache: &mut GlyphCache,
    fonts: &FontSet,
    term: &Terminal,
    row_idx: usize,
    cols: usize,
    geom: &CellGeometry,
    palette: &Palette,
    reverse_screen: bool,
    overlays: &OverlayInputs<'_>,
    sig: &RowOverlaySig,
) -> Arc<[u32]> {
    let cw = geom.metrics.width.max(1) as i32;
    let ch = geom.metrics.height.max(1) as i32;
    let w_px = (cols as i32).saturating_mul(cw).max(1);
    let h_px = ch;

    let default_bg = if reverse_screen {
        palette.foreground
    } else {
        palette.background
    };
    let default_bg_argb = default_bg.to_argb();
    let mut pixels = vec![default_bg_argb; (w_px as usize) * (h_px as usize)];

    let view_row = term.view_row(row_idx);
    let cells = view_row.cells();
    let col_count = cols.min(cells.len());

    // 1. Paint non-default cell backgrounds (merged horizontally for speed).
    let mut col = 0;
    while col < col_count {
        let cell = &cells[col];
        let (_fg, bg) = palette.resolve(&cell.style, reverse_screen, overlays.bold_is_bright);
        if bg != default_bg {
            let run_start = col;
            let run_bg = bg;
            col += 1;
            while col < col_count {
                let (_, next_bg) =
                    palette.resolve(&cells[col].style, reverse_screen, overlays.bold_is_bright);
                if next_bg != run_bg {
                    break;
                }
                col += 1;
            }
            fill_solid_rect(
                &mut pixels,
                w_px,
                h_px,
                run_start as i32 * cw,
                0,
                (col - run_start) as i32 * cw,
                h_px,
                run_bg.to_argb(),
            );
        } else {
            col += 1;
        }
    }

    // 2. Paint search match highlights (alpha blended so cell backgrounds stay coherent).
    for &(start, end, is_active) in &sig.search_spans {
        let color = if is_active {
            overlays.search_colors.1
        } else {
            overlays.search_colors.0
        };
        blend_rect(
            &mut pixels,
            w_px,
            h_px,
            start as i32 * cw,
            0,
            end.saturating_sub(start) as i32 * cw,
            h_px,
            color,
        );
    }

    // 3. Paint selection highlight.
    if let Some(sel) = &sig.selection {
        let start = sel.start.min(col_count);
        let end = sel.end.min(col_count);
        if start < end {
            blend_rect(
                &mut pixels,
                w_px,
                h_px,
                start as i32 * cw,
                0,
                (end - start) as i32 * cw,
                h_px,
                overlays.selection_color,
            );
        }
    }

    // 4. Paint glyphs, combining marks, underlines, and strikethrough via Surface + GlyphCache.
    {
        let Some(mut surface) = Surface::borrowed(&mut pixels, w_px, h_px, w_px as usize) else {
            return Arc::from(pixels);
        };
        let mut canvas = surface.canvas();

        for (c_idx, cell) in cells.iter().enumerate().take(col_count) {
            if cell.is_spacer() {
                continue;
            }
            let span = if cell.is_wide() { 2 } else { 1 };
            let (fg, _bg) = palette.resolve(&cell.style, reverse_screen, overlays.bold_is_bright);
            let fg_argb = fg.to_argb();
            let weight = if cell.style.attrs.contains(Attrs::BOLD) {
                Weight::SEMIBOLD
            } else {
                Weight::REGULAR
            };
            let cell_x = c_idx as i32 * cw;
            let italic = cell.style.attrs.contains(Attrs::ITALIC);

            if !cell.is_leading_spacer() && cell.ch != ' ' {
                let cstyle = CellStyle {
                    weight,
                    size: geom.font_px,
                    color: fg_argb,
                    span,
                };
                if italic {
                    let mut target = ObliqueTarget {
                        inner: &mut canvas,
                        baseline_y: geom.metrics.baseline as i32,
                    };
                    glyph_cache.draw_cell(
                        fonts,
                        cell.ch,
                        cstyle,
                        &geom.metrics,
                        cell_x,
                        0,
                        &mut target,
                    );
                    for mark in view_row.marks(c_idx) {
                        glyph_cache.draw_cell(
                            fonts,
                            mark,
                            cstyle,
                            &geom.metrics,
                            cell_x,
                            0,
                            &mut target,
                        );
                    }
                } else {
                    glyph_cache.draw_cell(
                        fonts,
                        cell.ch,
                        cstyle,
                        &geom.metrics,
                        cell_x,
                        0,
                        &mut canvas,
                    );
                    for mark in view_row.marks(c_idx) {
                        glyph_cache.draw_cell(
                            fonts,
                            mark,
                            cstyle,
                            &geom.metrics,
                            cell_x,
                            0,
                            &mut canvas,
                        );
                    }
                }
            }

            // Decorations (underline + strikethrough).
            let span_w = (span as i32).saturating_mul(cw);
            let ul = cell.style.attrs.underline();
            if ul != Underline::None {
                let ul_rgb = palette.color(cell.style.underline_color, fg);
                draw_underline(
                    &mut canvas,
                    cell_x,
                    span_w,
                    &geom.metrics,
                    ul,
                    rgb_to_color(ul_rgb),
                );
            }
            if cell.style.attrs.contains(Attrs::STRIKE) {
                canvas.fill_rect(
                    Rect::new(
                        cell_x,
                        geom.metrics.strikeout_row as i32,
                        span_w,
                        geom.metrics.line_thickness.max(1) as i32,
                    ),
                    rgb_to_color(fg),
                );
            }
        }

        // 5. Paint Ctrl-hovered link underline.
        if let Some((ls, le)) = sig.hovered_link
            && ls < le
        {
            let x = ls as i32 * cw;
            let w = (le - ls) as i32 * cw;
            let y = geom
                .metrics
                .underline_row
                .min(geom.metrics.height.saturating_sub(1)) as i32;
            canvas.fill_rect(
                Rect::new(x, y, w, geom.metrics.line_thickness.max(1) as i32),
                overlays.link_color,
            );
        }

        // 6. Paint cursor.
        if let Some(cur) = sig.cursor
            && cur.visible
            && cur.col < col_count
        {
            let span = if cur.wide { 2 } else { 1 };
            let cx = cur.col as i32 * cw;
            let cspan_w = (span as i32).saturating_mul(cw);
            let cur_color = rgb_to_color(palette.cursor);
            let thickness = geom.metrics.line_thickness.max(2) as i32;

            if !cur.focused {
                // Hollow 1px outline when unfocused.
                draw_rect_outline(&mut canvas, Rect::new(cx, 0, cspan_w, h_px), 1, cur_color);
            } else {
                match cur.shape {
                    CursorShape::Block => {
                        canvas.fill_rect(Rect::new(cx, 0, cspan_w, h_px), cur_color);
                        // Re-draw character on top of block cursor with contrasting color.
                        let cell = &cells[cur.col];
                        if !cell.is_spacer() && !cell.is_leading_spacer() && cell.ch != ' ' {
                            let contrast_fg = cursor_text_color(palette.cursor, palette.background);
                            let weight = if cell.style.attrs.contains(Attrs::BOLD) {
                                Weight::SEMIBOLD
                            } else {
                                Weight::REGULAR
                            };
                            let cstyle = CellStyle {
                                weight,
                                size: geom.font_px,
                                color: contrast_fg.to_argb(),
                                span,
                            };
                            if cell.style.attrs.contains(Attrs::ITALIC) {
                                let mut target = ObliqueTarget {
                                    inner: &mut canvas,
                                    baseline_y: geom.metrics.baseline as i32,
                                };
                                glyph_cache.draw_cell(
                                    fonts,
                                    cell.ch,
                                    cstyle,
                                    &geom.metrics,
                                    cx,
                                    0,
                                    &mut target,
                                );
                            } else {
                                glyph_cache.draw_cell(
                                    fonts,
                                    cell.ch,
                                    cstyle,
                                    &geom.metrics,
                                    cx,
                                    0,
                                    &mut canvas,
                                );
                            }
                            for mark in view_row.marks(cur.col) {
                                glyph_cache.draw_cell(
                                    fonts,
                                    mark,
                                    cstyle,
                                    &geom.metrics,
                                    cx,
                                    0,
                                    &mut canvas,
                                );
                            }
                        }
                    }
                    CursorShape::Underline => {
                        let uy = (h_px - thickness).max(0);
                        canvas.fill_rect(Rect::new(cx, uy, cspan_w, thickness), cur_color);
                    }
                    CursorShape::Bar => {
                        canvas.fill_rect(Rect::new(cx, 0, thickness, h_px), cur_color);
                    }
                }
            }
        }
    }

    Arc::from(pixels)
}

/// Mask target applying a crisp 2-tap antialiased oblique shear (~12 degrees) for synthetic italics.
struct ObliqueTarget<'a, T: MaskTarget + ?Sized> {
    inner: &'a mut T,
    baseline_y: i32,
}

impl<T: MaskTarget + ?Sized> MaskTarget for ObliqueTarget<'_, T> {
    fn mask(&mut self, x: i32, y: i32, w: u32, h: u32, stride: usize, coverage: &[u8], color: u32) {
        if w == 0 || h == 0 {
            return;
        }
        // Shear ~0.2125 px/row (12 deg) pivoting around baseline_y.
        let mut row_buf = vec![0u8; w as usize + 2];
        for r in 0..h as usize {
            let py = y + r as i32;
            let dy = self.baseline_y - py;
            // Fixed-point 8.8 shift: 54 / 256 ~= 0.2109.
            let shift_fp = dy * 54;
            let shift_int = shift_fp.div_euclid(256);
            let frac = shift_fp.rem_euclid(256) as u16;
            let inv_frac = 256 - frac;

            row_buf.fill(0);
            let src_off = r * stride;
            for c in 0..w as usize {
                let cov = u16::from(*coverage.get(src_off + c).unwrap_or(&0));
                if cov == 0 {
                    continue;
                }
                let a0 = ((cov * inv_frac + 128) >> 8) as u8;
                let a1 = ((cov * frac + 128) >> 8) as u8;
                row_buf[c] = row_buf[c].saturating_add(a0);
                row_buf[c + 1] = row_buf[c + 1].saturating_add(a1);
            }
            let out_w = w + 1;
            self.inner.mask(
                x.saturating_add(shift_int),
                py,
                out_w,
                1,
                out_w as usize,
                &row_buf[..out_w as usize],
                color,
            );
        }
    }
}

fn draw_underline(
    canvas: &mut fe_gfx::Canvas<'_>,
    x: i32,
    w: i32,
    metrics: &CellMetrics,
    style: Underline,
    color: Color,
) {
    let t = metrics.line_thickness.max(1) as i32;
    let y = metrics.underline_row as i32;
    let max_y = (metrics.height as i32 - t).max(0);
    match style {
        Underline::None => {}
        Underline::Single => {
            canvas.fill_rect(Rect::new(x, y.min(max_y), w, t), color);
        }
        Underline::Double => {
            let y1 = y.saturating_sub(1).max(0);
            let y2 = (y1 + t + 1).min(max_y);
            canvas.fill_rect(Rect::new(x, y1, w, t), color);
            canvas.fill_rect(Rect::new(x, y2, w, t), color);
        }
        Underline::Dotted => {
            let mut px = x;
            while px < x + w {
                let dw = t.min(x + w - px);
                canvas.fill_rect(Rect::new(px, y.min(max_y), dw, t), color);
                px += t * 2;
            }
        }
        Underline::Dashed => {
            let dash = (w / 2).max(2);
            let gap = (t * 2).max(2);
            let mut px = x;
            while px < x + w {
                let dw = dash.min(x + w - px);
                canvas.fill_rect(Rect::new(px, y.min(max_y), dw, t), color);
                px += dash + gap;
            }
        }
        Underline::Curly => {
            let base = y.min(max_y);
            for dx in 0..w {
                let phase = (x + dx).rem_euclid(4);
                let off = match phase {
                    0 => 0,
                    1 => -1,
                    2 => 0,
                    _ => 1,
                };
                let py = (base + off).clamp(0, max_y);
                canvas.fill_rect(Rect::new(x + dx, py, 1, t), color);
            }
        }
    }
}

fn draw_rect_outline(canvas: &mut fe_gfx::Canvas<'_>, rect: Rect, t: i32, color: Color) {
    if rect.w <= 0 || rect.h <= 0 {
        return;
    }
    canvas.fill_rect(Rect::new(rect.x, rect.y, rect.w, t), color);
    canvas.fill_rect(Rect::new(rect.x, rect.y + rect.h - t, rect.w, t), color);
    canvas.fill_rect(Rect::new(rect.x, rect.y, t, rect.h), color);
    canvas.fill_rect(Rect::new(rect.x + rect.w - t, rect.y, t, rect.h), color);
}

#[allow(clippy::too_many_arguments)]
fn fill_solid_rect(
    pixels: &mut [u32],
    buf_w: i32,
    buf_h: i32,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    argb: u32,
) {
    let x0 = x.clamp(0, buf_w) as usize;
    let x1 = (x + w).clamp(0, buf_w) as usize;
    let y0 = y.clamp(0, buf_h) as usize;
    let y1 = (y + h).clamp(0, buf_h) as usize;
    if x1 <= x0 || y1 <= y0 {
        return;
    }
    let stride = buf_w as usize;
    for row in y0..y1 {
        let start = row * stride + x0;
        let end = row * stride + x1;
        pixels[start..end].fill(argb);
    }
}

#[allow(clippy::too_many_arguments)]
fn blend_rect(
    pixels: &mut [u32],
    buf_w: i32,
    buf_h: i32,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    color: Color,
) {
    let a = u32::from(color.a);
    if a == 0 {
        return;
    }
    let inv = 255 - a;
    let sr = u32::from(color.r) * a;
    let sg = u32::from(color.g) * a;
    let sb = u32::from(color.b) * a;

    let x0 = x.clamp(0, buf_w) as usize;
    let x1 = (x + w).clamp(0, buf_w) as usize;
    let y0 = y.clamp(0, buf_h) as usize;
    let y1 = (y + h).clamp(0, buf_h) as usize;
    if x1 <= x0 || y1 <= y0 {
        return;
    }
    let stride = buf_w as usize;
    for row in y0..y1 {
        let slice = &mut pixels[row * stride + x0..row * stride + x1];
        for px in slice {
            let dr = (*px >> 16) & 0xFF;
            let dg = (*px >> 8) & 0xFF;
            let db = *px & 0xFF;
            let r = (sr + dr * inv + 127) / 255;
            let g = (sg + dg * inv + 127) / 255;
            let b = (sb + db * inv + 127) / 255;
            *px = 0xFF00_0000 | (r << 16) | (g << 8) | b;
        }
    }
}

fn rgb_to_color(rgb: Rgb) -> Color {
    Color::rgb(rgb.r, rgb.g, rgb.b)
}

fn cursor_text_color(cursor: Rgb, fallback_bg: Rgb) -> Rgb {
    let lum = 299u32 * u32::from(cursor.r) + 587 * u32::from(cursor.g) + 114 * u32::from(cursor.b);
    let bg_lum = 299u32 * u32::from(fallback_bg.r)
        + 587 * u32::from(fallback_bg.g)
        + 114 * u32::from(fallback_bg.b);
    if lum.abs_diff(bg_lum) > 90_000 {
        fallback_bg
    } else if lum > 140_000 {
        Rgb {
            r: 16,
            g: 18,
            b: 22,
        }
    } else {
        Rgb {
            r: 248,
            g: 250,
            b: 252,
        }
    }
}
