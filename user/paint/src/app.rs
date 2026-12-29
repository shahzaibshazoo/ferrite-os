//! Interactive `fe-ui` application for Ferrite `paint`.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::time::Duration;
use fe_abi::input::{
    KEY_0, KEY_1, KEY_B, KEY_BACKSPACE, KEY_C, KEY_D, KEY_DELETE, KEY_E, KEY_ENTER, KEY_EQUAL,
    KEY_ESC, KEY_G, KEY_I, KEY_L, KEY_LEFTBRACE, KEY_M, KEY_MINUS, KEY_N, KEY_O, KEY_P,
    KEY_RIGHTBRACE, KEY_S, KEY_SPACE, KEY_T, KEY_U, KEY_V, KEY_X, KEY_Y, KEY_Z,
};
use fe_font::GlyphCache;
use fe_image::Format;
use fe_ui::{
    App, ButtonStyle, Color, DialogSpec, FileChooserMode, FileChooserResult, KeyAction, Point,
    PointerButton, PointerShape, Proxy, RectF, Size, StackLayout, TextFieldOptions, Ui, UiEvent,
};

use crate::canvas::{
    ActiveSelection, Anchor, DEFAULT_HISTORY_BUDGET, PaintCanvas, RectI, SelectionClipboard,
    ShapeMode, Tool, ViewportCache, floor_f32, round_f32, straight_to_premul,
};
use crate::config::{LaunchArgs, PaintConfig, default_config_path};
use crate::worker::{IoOutcome, IoTask, PaintWorker, SaveFollowUp, format_from_path};

const TOOLBAR_H: f32 = 40.0;
const OPTIONS_H: f32 = 34.0;
const TOOL_RAIL_W: f32 = 46.0;
const PALETTE_H: f32 = 34.0;
const STATUS_H: f32 = 26.0;

const ZOOM_MIN: f32 = 0.25;
const ZOOM_MAX: f32 = 16.0;
const ZOOM_STEPS: [f32; 11] = [0.25, 0.33, 0.5, 0.75, 1.0, 1.5, 2.0, 4.0, 6.0, 8.0, 16.0];

/// Curated 24-swatch palette combining neutral tones, Ferrite accents, and primary/pastel colors.
pub const PALETTE_COLORS: [u32; 24] = [
    0xFF00_0000, // Black
    0xFF2B_323B, // Charcoal
    0xFF6B_7582, // Slate
    0xFFAD_B6C2, // Silver
    0xFFE2_E7EE, // Light gray
    0xFFFF_FFFF, // White
    0xFF0B_7358, // Enamel
    0xFF1F_7A3D, // Forest
    0xFF2E_A043, // Emerald
    0xFF7B_C96F, // Sage
    0xFF1E_5FA8, // Cobalt
    0xFF38_8BFD, // Sky
    0xFF0E_9AA7, // Teal
    0xFF79_C0FF, // Ice
    0xFF7A_3E9D, // Plum
    0xFFA3_71F7, // Violet
    0xFFD9_46A8, // Magenta
    0xFFF7_78BA, // Rose
    0xFFC6_2828, // Crimson
    0xFFE5_534B, // Coral
    0xFFB4_532A, // Copper
    0xFFD9_7706, // Amber
    0xFFEAB308,  // Gold
    0xFFFDE047,  // Lemon
];

/// Configuration bundle passed to [`PaintApp::new`].
#[derive(Clone, Debug)]
pub struct PaintOptions {
    pub config: PaintConfig,
    pub config_path: Option<String>,
    pub launch: LaunchArgs,
    pub history_budget: usize,
    pub proxy: Option<Proxy>,
}

impl Default for PaintOptions {
    fn default() -> Self {
        Self {
            config: PaintConfig::default(),
            config_path: default_config_path(),
            launch: LaunchArgs::default(),
            history_budget: DEFAULT_HISTORY_BUDGET,
            proxy: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
enum ActiveDialog {
    None,
    NewDocument {
        width: u32,
        height: u32,
        bg_mode: usize, // 0 = transparent, 1 = white, 2 = secondary
    },
    OpenFile {
        path: String,
    },
    SaveFile {
        path: String,
        format: Format,
        jpeg_quality: u8,
        follow_up: SaveFollowUp,
    },
    ColorPicker {
        editing_secondary: bool,
        color: Color,
        alpha: u8,
    },
    Resize {
        is_canvas: bool,
        width: u32,
        height: u32,
        lock_aspect: bool,
        smooth: bool,
        anchor: Anchor,
    },
    UnsavedConfirm {
        action: PendingAction,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PendingAction {
    NewDoc,
    OpenDialog,
    CloseWindow,
}

#[derive(Clone, Debug)]
struct Notice {
    text: String,
    is_error: bool,
}

#[derive(Clone, Debug)]
enum DragMode {
    None,
    Pan {
        start_screen: Point,
        start_pan: (f32, f32),
    },
    Stroke {
        last_canvas: (f32, f32),
        use_secondary: bool,
    },
    Shape {
        start: (i32, i32),
        current: (i32, i32),
        use_secondary: bool,
    },
    SelectCreate {
        start: (i32, i32),
        current: (i32, i32),
    },
    SelectMove {
        grab_offset: (i32, i32),
    },
}

/// Graphical drawing application implementing [`fe_ui::App`].
pub struct PaintApp {
    config: PaintConfig,
    config_path: Option<String>,
    canvas: PaintCanvas,
    viewport_cache: ViewportCache,
    glyph_cache: GlyphCache,
    worker: PaintWorker,

    file_path: Option<String>,
    file_format: Format,
    dirty: bool,
    transparent_bg: bool,

    tool: Tool,
    shape_mode: ShapeMode,
    zoom: f32,
    pan_x: f32,
    pan_y: f32,
    fit_on_next_frame: bool,

    drag: DragMode,
    space_pan_active: bool,
    pointer_canvas: Option<(i32, i32)>,
    last_viewport_rect: RectF,

    polygon_points: Vec<(i32, i32)>,
    text_anchor: Option<(i32, i32)>,
    text_draft: String,

    selection: Option<ActiveSelection>,
    clipboard: Option<SelectionClipboard>,

    dialog: ActiveDialog,
    notice: Option<Notice>,
    allow_close_now: bool,
    request_close_after_save: bool,
    open_gen: u64,
    doc_gen: u64,
    config_dirty_ms: Option<u32>,
}

impl PaintApp {
    /// Creates a new paint application instance from [`PaintOptions`].
    pub fn new(opts: PaintOptions) -> Self {
        let transparent = opts
            .launch
            .transparent
            .unwrap_or(opts.config.transparent_bg);
        let w = opts.launch.width.unwrap_or(opts.config.default_width);
        let h = opts.launch.height.unwrap_or(opts.config.default_height);
        let bg = if transparent { 0 } else { 0xFFFF_FFFF };
        let worker = PaintWorker::spawn(opts.proxy);

        let mut app = Self {
            config: opts.config,
            config_path: opts.config_path,
            canvas: PaintCanvas::new(w, h, bg, opts.history_budget),
            viewport_cache: ViewportCache::new(),
            glyph_cache: GlyphCache::new(1024 * 1024),
            worker,
            file_path: None,
            file_format: Format::Png,
            dirty: false,
            transparent_bg: transparent,
            tool: Tool::Brush,
            shape_mode: ShapeMode::Outline,
            zoom: 1.0,
            pan_x: 0.0,
            pan_y: 0.0,
            fit_on_next_frame: true,
            drag: DragMode::None,
            space_pan_active: false,
            pointer_canvas: None,
            last_viewport_rect: RectF::new(46.0, 74.0, 900.0, 500.0),
            polygon_points: Vec::new(),
            text_anchor: None,
            text_draft: String::new(),
            selection: None,
            clipboard: None,
            dialog: ActiveDialog::None,
            notice: None,
            allow_close_now: false,
            request_close_after_save: false,
            open_gen: 0,
            doc_gen: 1,
            config_dirty_ms: None,
        };

        if let Some(path) = opts.launch.initial_path {
            app.open_path_async(path);
        }
        app
    }

    /// Creates a `PaintApp` wired to an event-loop [`Proxy`] for background worker wakeups.
    pub fn new_with_proxy(proxy: Proxy, launch: LaunchArgs) -> Self {
        let cfg_path = default_config_path();
        let config = cfg_path
            .as_deref()
            .map(PaintConfig::load_from)
            .unwrap_or_default();
        Self::new(PaintOptions {
            config,
            config_path: cfg_path,
            launch,
            history_budget: DEFAULT_HISTORY_BUDGET,
            proxy: Some(proxy),
        })
    }

    /// Returns a reference to the underlying pixel canvas.
    pub fn canvas(&self) -> &PaintCanvas {
        &self.canvas
    }

    /// Returns a mutable reference to the underlying pixel canvas.
    pub fn canvas_mut(&mut self) -> &mut PaintCanvas {
        &mut self.canvas
    }

    /// Returns the active drawing tool.
    pub fn tool(&self) -> Tool {
        self.tool
    }

    /// Selects a drawing tool, committing any floating selection or pending polygon first.
    pub fn set_tool(&mut self, tool: Tool) {
        if self.tool != tool {
            self.commit_selection();
            self.polygon_points.clear();
            if tool != Tool::Text {
                self.text_anchor = None;
            }
            self.tool = tool;
        }
    }

    /// Returns the active shape outline/fill mode.
    pub fn shape_mode(&self) -> ShapeMode {
        self.shape_mode
    }

    /// Sets shape outline/fill mode.
    pub fn set_shape_mode(&mut self, mode: ShapeMode) {
        self.shape_mode = mode;
    }

    /// Returns the current zoom factor (`0.25..=16.0`).
    pub fn zoom(&self) -> f32 {
        self.zoom
    }

    /// Sets zoom factor directly (clamped to `0.25..=16.0`).
    pub fn set_zoom(&mut self, zoom: f32) {
        self.zoom = zoom.clamp(ZOOM_MIN, ZOOM_MAX);
        self.fit_on_next_frame = false;
    }

    /// Returns whether the pixel grid is enabled for `>= 400%` zoom.
    pub fn show_grid(&self) -> bool {
        self.config.show_grid
    }

    /// Returns primary color as straight `0xAARRGGBB`.
    pub fn primary_color(&self) -> u32 {
        self.config.primary_color
    }

    /// Returns secondary color as straight `0xAARRGGBB`.
    pub fn secondary_color(&self) -> u32 {
        self.config.secondary_color
    }

    /// Sets primary color (straight `0xAARRGGBB`).
    pub fn set_primary_color(&mut self, argb: u32) {
        self.config.primary_color = argb;
        self.persist_config();
    }

    /// Sets secondary color (straight `0xAARRGGBB`).
    pub fn set_secondary_color(&mut self, argb: u32) {
        self.config.secondary_color = argb;
        self.persist_config();
    }

    /// Swaps primary and secondary colors.
    pub fn swap_colors(&mut self) {
        core::mem::swap(
            &mut self.config.primary_color,
            &mut self.config.secondary_color,
        );
        self.persist_config();
    }

    /// Sets brush/pencil/shape size in pixels (`1..=64`).
    pub fn set_brush_size(&mut self, size: u32) {
        self.config.brush_size = size.clamp(1, 64);
    }

    /// Sets brush/eraser softness (`0.0..=1.0`).
    pub fn set_brush_softness(&mut self, softness: f32) {
        self.config.brush_softness = softness.clamp(0.0, 1.0);
    }

    /// Sets bucket fill tolerance (`0..=128`).
    pub fn set_fill_tolerance(&mut self, tol: u8) {
        self.config.fill_tolerance = tol.min(128);
    }

    /// Sets rounded rectangle corner radius (`2..=64`).
    pub fn set_corner_radius(&mut self, radius: u32) {
        self.config.corner_radius = radius.clamp(2, 64);
    }

    /// Sets text tool font size (`10..=96`).
    pub fn set_text_size(&mut self, size: u32) {
        self.config.text_size = size.clamp(10, 96);
    }

    /// Returns true if the document has unsaved edits.
    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    /// Returns the currently associated file path, if any.
    pub fn file_path(&self) -> Option<&str> {
        self.file_path.as_deref()
    }

    /// Returns true while a background open or save operation is active.
    pub fn is_busy(&self) -> bool {
        self.worker.is_busy()
    }

    /// Returns the current error or status banner text if any.
    pub fn notice_text(&self) -> Option<(&str, bool)> {
        self.notice.as_ref().map(|n| (n.text.as_str(), n.is_error))
    }

    /// Returns the number of viewport pixels re-rasterized on the last frame (proves dirty-rect updates).
    pub fn last_viewport_updated_pixels(&self) -> usize {
        self.viewport_cache.last_updated_pixels
    }

    /// Returns active selection rectangle if any.
    pub fn selection_rect(&self) -> Option<RectI> {
        self.selection.as_ref().map(|s| s.rect)
    }

    /// Starts an asynchronous file open on the background worker.
    pub fn open_path_async(&mut self, path: String) {
        self.drag = DragMode::None;
        self.canvas.end_stroke();
        self.notice = None;
        self.open_gen = self.open_gen.wrapping_add(1);
        self.worker.submit(IoTask::Open {
            path,
            open_gen: self.open_gen,
        });
    }

    /// Starts an asynchronous atomic save to `path` in `format`.
    pub fn save_as_async(&mut self, path: String, format: Format) {
        self.commit_selection();
        let img = self.canvas.to_image();
        let doc_gen = self.doc_gen;
        let edit_gen = self.canvas.generation();
        self.worker.submit(IoTask::Save {
            path,
            format,
            jpeg_quality: self.config.jpeg_quality,
            image: img,
            doc_gen,
            edit_gen,
            follow_up: SaveFollowUp::None,
        });
    }

    /// Creates a brand new blank canvas immediately.
    pub fn new_canvas(&mut self, width: u32, height: u32, transparent: bool, bg_argb: u32) {
        self.drag = DragMode::None;
        self.open_gen = self.open_gen.wrapping_add(1);
        self.doc_gen = self.doc_gen.wrapping_add(1);
        self.selection = None;
        self.polygon_points.clear();
        self.text_anchor = None;
        self.transparent_bg = transparent;
        let bg = if transparent {
            0
        } else {
            straight_to_premul(bg_argb | 0xFF00_0000)
        };
        let budget = self.canvas.history_stats().budget_bytes;
        self.canvas = PaintCanvas::new(width, height, bg, budget);
        self.viewport_cache.invalidate();
        self.file_path = None;
        self.file_format = Format::Png;
        self.dirty = false;
        self.fit_on_next_frame = true;
        self.notice = None;
    }

    /// Sets active selection rectangle directly (also handy for scripted automation).
    pub fn set_selection(&mut self, rect: RectI) {
        self.commit_selection();
        let cl = rect.clamp_to(self.canvas.width(), self.canvas.height());
        if !cl.is_empty() {
            self.selection = Some(ActiveSelection {
                rect: cl,
                floating: None,
                source_hole: None,
            });
        }
    }

    /// Lifts the active selection into a movable floating buffer if not already lifted.
    /// Defers clearing the source hole until commit so move + commit is one atomic undo entry.
    pub fn lift_selection(&mut self) {
        let Some(sel) = self.selection.as_mut() else {
            return;
        };
        if sel.floating.is_some() {
            return;
        }
        let rect = sel.rect;
        if let Some(clip) = self.canvas.copy_rect(rect) {
            let hole = if self.transparent_bg {
                0
            } else {
                straight_to_premul(self.config.secondary_color | 0xFF00_0000)
            };
            sel.floating = Some(clip.pixels);
            sel.source_hole = Some((rect, hole));
            self.dirty = true;
            self.viewport_cache.invalidate();
        }
    }

    /// Moves the active selection by `(dx, dy)` canvas pixels (lifting it first if needed).
    pub fn move_selection_by(&mut self, dx: i32, dy: i32) {
        if dx == 0 && dy == 0 {
            return;
        }
        self.lift_selection();
        if let Some(sel) = self.selection.as_mut() {
            sel.rect.x += dx;
            sel.rect.y += dy;
            self.viewport_cache.invalidate();
        }
    }

    /// Stamps any floating selection back onto the canvas in one atomic undo entry and clears it.
    pub fn commit_selection(&mut self) {
        if let Some(sel) = self.selection.take() {
            if let Some(px) = sel.floating {
                let r = self
                    .canvas
                    .apply_selection_commit(sel.source_hole, sel.rect, &px);
                if !r.is_empty() {
                    self.dirty = true;
                }
            }
            self.viewport_cache.invalidate();
        }
    }

    /// Copies the active selection to the internal pixel clipboard.
    pub fn copy_selection(&mut self) -> bool {
        let Some(sel) = &self.selection else {
            return false;
        };
        if let Some(px) = &sel.floating {
            self.clipboard = Some(SelectionClipboard {
                width: sel.rect.w as u32,
                height: sel.rect.h as u32,
                pixels: px.clone(),
            });
            self.set_info(String::from("Copied selection."));
            true
        } else if let Some(clip) = self.canvas.copy_rect(sel.rect) {
            self.clipboard = Some(clip);
            self.set_info(String::from("Copied selection."));
            true
        } else {
            false
        }
    }

    /// Pastes the internal pixel clipboard as a movable floating selection at `(8, 8)`.
    pub fn paste_selection(&mut self) -> bool {
        let Some(clip) = self.clipboard.clone() else {
            return false;
        };
        self.commit_selection();
        self.tool = Tool::Select;
        let x = 8.min(
            (self.canvas.width() as i32)
                .saturating_sub(clip.width as i32)
                .max(0),
        );
        let y = 8.min(
            (self.canvas.height() as i32)
                .saturating_sub(clip.height as i32)
                .max(0),
        );
        self.selection = Some(ActiveSelection {
            rect: RectI::new(x, y, clip.width as i32, clip.height as i32),
            floating: Some(clip.pixels),
            source_hole: None,
        });
        self.dirty = true;
        self.viewport_cache.invalidate();
        self.set_info(String::from(
            "Pasted floating selection. Drag to move, Enter to stamp.",
        ));
        true
    }

    /// Crops the canvas to the active selection rectangle.
    pub fn crop_to_selection(&mut self) -> bool {
        self.drag = DragMode::None;
        let Some(sel) = self.selection.take() else {
            return false;
        };
        if let Some(px) = sel.floating {
            self.canvas
                .apply_selection_commit(sel.source_hole, sel.rect, &px);
        }
        let ok = self.canvas.crop(sel.rect);
        if ok {
            self.dirty = true;
            self.viewport_cache.invalidate();
            self.fit_on_next_frame = true;
            self.set_info(format!(
                "Cropped to {} x {} px.",
                self.canvas.width(),
                self.canvas.height()
            ));
        }
        ok
    }

    /// Deletes the active selection contents.
    pub fn delete_selection(&mut self) {
        self.drag = DragMode::None;
        let Some(sel) = self.selection.take() else {
            return;
        };
        if sel.floating.is_none() {
            let fill = if self.transparent_bg {
                0
            } else {
                straight_to_premul(self.config.secondary_color | 0xFF00_0000)
            };
            self.canvas.clear_rect(sel.rect, fill);
            self.dirty = true;
        } else if let Some((hrect, hfill)) = sel.source_hole {
            self.canvas.clear_rect(hrect, hfill);
            self.dirty = true;
        }
        self.viewport_cache.invalidate();
    }

    /// Undoes the last canvas edit. Discards an uncommitted floating selection first without
    /// pushing a spurious history entry.
    pub fn undo(&mut self) -> bool {
        self.drag = DragMode::None;
        if let Some(sel) = &self.selection
            && sel.floating.is_some()
        {
            self.selection = None;
            self.viewport_cache.invalidate();
            return true;
        }
        self.selection = None;
        if self.canvas.undo() {
            self.dirty = true;
            true
        } else {
            false
        }
    }

    /// Redoes the last undone canvas edit without pushing history or wiping the redo stack.
    pub fn redo(&mut self) -> bool {
        self.drag = DragMode::None;
        if let Some(sel) = &self.selection {
            if sel.floating.is_some() {
                return false;
            }
            self.selection = None;
        }
        if self.canvas.redo() {
            self.dirty = true;
            true
        } else {
            false
        }
    }

    /// Rotates canvas 90 degrees clockwise.
    pub fn rotate_cw(&mut self) {
        self.drag = DragMode::None;
        self.commit_selection();
        self.canvas.rotate_90_cw();
        self.dirty = true;
        self.viewport_cache.invalidate();
    }

    /// Rotates canvas 90 degrees counter-clockwise.
    pub fn rotate_ccw(&mut self) {
        self.drag = DragMode::None;
        self.commit_selection();
        self.canvas.rotate_90_ccw();
        self.dirty = true;
        self.viewport_cache.invalidate();
    }

    /// Flips canvas horizontally.
    pub fn flip_h(&mut self) {
        self.drag = DragMode::None;
        self.commit_selection();
        self.canvas.flip_horizontal();
        self.dirty = true;
        self.viewport_cache.invalidate();
    }

    /// Flips canvas vertically.
    pub fn flip_v(&mut self) {
        self.drag = DragMode::None;
        self.commit_selection();
        self.canvas.flip_vertical();
        self.dirty = true;
        self.viewport_cache.invalidate();
    }

    /// Inverts all RGB channels while preserving alpha.
    pub fn invert(&mut self) {
        self.drag = DragMode::None;
        self.commit_selection();
        self.canvas.invert_colors();
        self.dirty = true;
    }

    /// Resizes canvas keeping existing pixels at 1:1 anchored at `anchor`.
    pub fn resize_canvas(&mut self, new_w: u32, new_h: u32, anchor: Anchor) {
        self.drag = DragMode::None;
        self.commit_selection();
        let fill = if self.transparent_bg {
            0
        } else {
            straight_to_premul(self.config.secondary_color | 0xFF00_0000)
        };
        match self.canvas.resize_canvas(new_w, new_h, anchor, fill) {
            Ok(()) => {
                self.dirty = true;
                self.viewport_cache.invalidate();
                self.set_info(format!("Canvas resized to {new_w} x {new_h} px."));
            }
            Err(e) => self.set_error(String::from(e)),
        }
    }

    /// Resamples the image to `new_w x new_h`.
    pub fn resize_image(&mut self, new_w: u32, new_h: u32, smooth: bool) {
        self.drag = DragMode::None;
        self.commit_selection();
        match self.canvas.resize_image(new_w, new_h, smooth) {
            Ok(()) => {
                self.dirty = true;
                self.viewport_cache.invalidate();
                self.set_info(format!("Image resized to {new_w} x {new_h} px."));
            }
            Err(e) => self.set_error(String::from(e)),
        }
    }

    /// Opens the color picker dialog for primary (`false`) or secondary (`true`) color.
    pub fn open_color_dialog(&mut self, secondary: bool) {
        let argb = if secondary {
            self.config.secondary_color
        } else {
            self.config.primary_color
        };
        let a = ((argb >> 24) & 0xFF) as u8;
        let r = ((argb >> 16) & 0xFF) as u8;
        let g = ((argb >> 8) & 0xFF) as u8;
        let b = (argb & 0xFF) as u8;
        self.dialog = ActiveDialog::ColorPicker {
            editing_secondary: secondary,
            color: Color::rgba(r, g, b, 255),
            alpha: a,
        };
    }

    /// Opens the resize dialog (image or canvas mode).
    pub fn open_resize_dialog(&mut self, is_canvas: bool) {
        self.dialog = ActiveDialog::Resize {
            is_canvas,
            width: self.canvas.width(),
            height: self.canvas.height(),
            lock_aspect: true,
            smooth: true,
            anchor: Anchor::Center,
        };
    }

    /// Stamps `text` at `(x, y)` using `ui`-provided fonts (used by Text tool and tests).
    pub fn stamp_text_with_fonts(&mut self, x: i32, y: i32, text: &str, fonts: &fe_font::FontSet) {
        if text.is_empty() {
            return;
        }
        self.canvas.draw_text(
            x,
            y,
            text,
            self.config.text_size,
            self.config.primary_color,
            fonts,
            &mut self.glyph_cache,
        );
        self.dirty = true;
    }

    fn set_info(&mut self, text: String) {
        self.notice = Some(Notice {
            text,
            is_error: false,
        });
    }

    fn set_error(&mut self, text: String) {
        self.notice = Some(Notice {
            text,
            is_error: true,
        });
    }

    fn persist_config(&self) {
        if let Some(p) = &self.config_path {
            let _ = self.config.save_to(p);
        }
    }

    fn drain_worker(&mut self) {
        for out in self.worker.drain_outcomes() {
            match out {
                IoOutcome::Opened { open_gen, result } => {
                    if open_gen != self.open_gen {
                        continue;
                    }
                    match result {
                        Ok(opened) => {
                            let budget = self.canvas.history_stats().budget_bytes;
                            match PaintCanvas::from_image(opened.image, budget) {
                                Ok(c) => {
                                    let opaque = c.pixels().iter().all(|&p| (p >> 24) == 255);
                                    self.drag = DragMode::None;
                                    self.doc_gen = self.doc_gen.wrapping_add(1);
                                    self.canvas = c;
                                    self.transparent_bg = !opaque;
                                    self.file_path = Some(opened.path.clone());
                                    self.file_format = if opened.format.can_encode() {
                                        opened.format
                                    } else {
                                        Format::Png
                                    };
                                    self.dirty = false;
                                    self.selection = None;
                                    self.polygon_points.clear();
                                    self.text_anchor = None;
                                    self.viewport_cache.invalidate();
                                    self.fit_on_next_frame = true;
                                    if opened.truncated {
                                        self.set_error(format!(
                                            "Opened '{}', but the file appeared truncated.",
                                            basename(&opened.path)
                                        ));
                                    } else {
                                        self.set_info(format!(
                                            "Opened '{}' ({} x {} px).",
                                            basename(&opened.path),
                                            self.canvas.width(),
                                            self.canvas.height()
                                        ));
                                    }
                                }
                                Err(e) => self.set_error(String::from(e)),
                            }
                        }
                        Err(err) => self.set_error(err),
                    }
                }
                IoOutcome::Saved {
                    path,
                    format,
                    doc_gen,
                    edit_gen,
                    follow_up,
                    result,
                } => {
                    if doc_gen != self.doc_gen {
                        continue;
                    }
                    match result {
                        Ok(()) => {
                            self.file_path = Some(path.clone());
                            self.file_format = format;
                            let unchanged_since_save = self.canvas.generation() == edit_gen
                                && self.selection.as_ref().is_none_or(|s| s.floating.is_none());
                            if unchanged_since_save {
                                self.dirty = false;
                            }
                            self.set_info(format!(
                                "Saved '{}' ({}).",
                                basename(&path),
                                format.name()
                            ));
                            if unchanged_since_save {
                                match follow_up {
                                    SaveFollowUp::None => {}
                                    SaveFollowUp::NewDoc => self.open_new_dialog(),
                                    SaveFollowUp::OpenDialog => self.open_file_dialog(),
                                    SaveFollowUp::CloseWindow => {
                                        self.allow_close_now = true;
                                        self.request_close_after_save = true;
                                    }
                                }
                            }
                        }
                        Err(err) => self.set_error(err),
                    }
                }
            }
        }
    }

    fn zoom_step(&mut self, dir: i32, anchor: Option<Point>) {
        let target = if dir > 0 {
            ZOOM_STEPS
                .iter()
                .copied()
                .find(|&z| z > self.zoom * 1.02)
                .unwrap_or(ZOOM_MAX)
        } else {
            ZOOM_STEPS
                .iter()
                .rev()
                .copied()
                .find(|&z| z < self.zoom * 0.98)
                .unwrap_or(ZOOM_MIN)
        };
        self.apply_zoom_at(target, anchor);
    }

    fn apply_zoom_at(&mut self, target_zoom: f32, anchor: Option<Point>) {
        let new_zoom = target_zoom.clamp(ZOOM_MIN, ZOOM_MAX);
        if (new_zoom - self.zoom).abs() < 1e-4 {
            return;
        }
        let vp = self.last_viewport_rect;
        let cx = vp.x + vp.w * 0.5;
        let cy = vp.y + vp.h * 0.5;
        let pt = anchor.unwrap_or(Point::new(cx, cy));
        let ratio = new_zoom / self.zoom;
        self.pan_x = (pt.x - cx) - ((pt.x - cx) - self.pan_x) * ratio;
        self.pan_y = (pt.y - cy) - ((pt.y - cy) - self.pan_y) * ratio;
        self.zoom = new_zoom;
        self.fit_on_next_frame = false;
    }

    fn fit_to_viewport(&mut self) {
        let vp = self.last_viewport_rect;
        let avail_w = (vp.w - 32.0).max(64.0);
        let avail_h = (vp.h - 32.0).max(64.0);
        let sx = avail_w / (self.canvas.width() as f32).max(1.0);
        let sy = avail_h / (self.canvas.height() as f32).max(1.0);
        self.zoom = sx.min(sy).min(1.0).clamp(ZOOM_MIN, ZOOM_MAX);
        self.pan_x = 0.0;
        self.pan_y = 0.0;
        self.fit_on_next_frame = false;
    }

    fn canvas_screen_rect(&self, vp: RectF) -> RectF {
        let w = (self.canvas.width() as f32) * self.zoom;
        let h = (self.canvas.height() as f32) * self.zoom;
        let x = vp.x + (vp.w - w) * 0.5 + self.pan_x;
        let y = vp.y + (vp.h - h) * 0.5 + self.pan_y;
        RectF::new(x, y, w, h)
    }

    fn screen_to_canvas(&self, pos: Point, vp: RectF) -> (f32, f32) {
        let cr = self.canvas_screen_rect(vp);
        ((pos.x - cr.x) / self.zoom, (pos.y - cr.y) / self.zoom)
    }

    fn canvas_to_screen(&self, cx: f32, cy: f32, vp: RectF) -> Point {
        let cr = self.canvas_screen_rect(vp);
        Point::new(cr.x + cx * self.zoom, cr.y + cy * self.zoom)
    }

    fn trigger_save(&mut self, force_dialog: bool, follow_up: SaveFollowUp) {
        self.commit_selection();
        if !force_dialog && let Some(path) = self.file_path.clone() {
            let fmt = self.file_format;
            let img = self.canvas.to_image();
            let doc_gen = self.doc_gen;
            let edit_gen = self.canvas.generation();
            self.worker.submit(IoTask::Save {
                path,
                format: fmt,
                jpeg_quality: self.config.jpeg_quality,
                image: img,
                doc_gen,
                edit_gen,
                follow_up,
            });
            return;
        }
        let suggested = self.file_path.clone().unwrap_or_else(|| {
            let home = fe_ulib::env::var("HOME").unwrap_or_else(|_| String::from("/tmp"));
            format!("{}/drawing.png", home.trim_end_matches('/'))
        });
        let fmt = format_from_path(&suggested);
        self.dialog = ActiveDialog::SaveFile {
            path: suggested,
            format: fmt,
            jpeg_quality: self.config.jpeg_quality,
            follow_up,
        };
    }

    fn open_file_dialog(&mut self) {
        let home = fe_ulib::env::var("HOME").unwrap_or_else(|_| String::from("/tmp"));
        self.dialog = ActiveDialog::OpenFile { path: home };
    }

    fn request_new_doc(&mut self) {
        if self.dirty {
            self.dialog = ActiveDialog::UnsavedConfirm {
                action: PendingAction::NewDoc,
            };
        } else {
            self.open_new_dialog();
        }
    }

    fn open_new_dialog(&mut self) {
        self.dialog = ActiveDialog::NewDocument {
            width: self.config.default_width,
            height: self.config.default_height,
            bg_mode: if self.config.transparent_bg { 0 } else { 1 },
        };
    }

    fn request_open_dialog(&mut self) {
        if self.dirty {
            self.dialog = ActiveDialog::UnsavedConfirm {
                action: PendingAction::OpenDialog,
            };
        } else {
            self.open_file_dialog();
        }
    }

    fn shape_colors(&self, use_secondary: bool) -> (Option<u32>, Option<u32>) {
        let fg = if use_secondary {
            self.config.secondary_color
        } else {
            self.config.primary_color
        };
        let bg = if use_secondary {
            self.config.primary_color
        } else {
            self.config.secondary_color
        };
        match self.shape_mode {
            ShapeMode::Outline => (Some(fg), None),
            ShapeMode::Filled => (None, Some(fg)),
            ShapeMode::Both => (Some(fg), Some(bg)),
        }
    }

    fn draw_toolbar(&mut self, ui: &mut Ui<'_>, rect: RectF) {
        let colors = *ui.colors();
        let fonts = *ui.fonts();
        ui.painter().fill_rect(rect, colors.surface2);
        ui.painter()
            .hline(rect.x, rect.bottom() - 1.0, rect.w, colors.line);

        let interactive = self.dialog == ActiveDialog::None;
        let mut x = rect.x + 8.0;
        let y = rect.y + 6.0;
        let h = 28.0;

        let btn = |ui: &mut Ui<'_>,
                   x: &mut f32,
                   id: &str,
                   label: &str,
                   w: f32,
                   active: bool,
                   enabled: bool|
         -> bool {
            let r = RectF::new(*x, y, w, h);
            *x += w + 4.0;
            let wid = ui.make_id(id);
            let resp = ui.interact(wid, r, enabled && interactive);
            ui.record_widget(wid, "button", label, r);
            let bg = if !enabled {
                colors.surface2
            } else if active {
                colors.accent_soft
            } else if resp.pressed {
                colors.pressed
            } else if resp.hovered {
                colors.hover
            } else {
                colors.surface
            };
            let border = if active { colors.accent } else { colors.line };
            ui.painter().fill_round_rect(r, 6.0, bg);
            ui.painter().stroke_round_rect(r, 6.0, 1.0, border);
            let mut st = fonts.caption;
            st.color = if !enabled {
                colors.text3.premultiplied()
            } else if active {
                colors.accent_text.premultiplied()
            } else {
                colors.text.premultiplied()
            };
            let tw = ui.measure_text(label, st).w;
            ui.painter()
                .text(Point::new(r.x + (r.w - tw) * 0.5, r.y + 7.0), label, st);
            if resp.hovered && enabled && interactive {
                ui.set_pointer(PointerShape::Hand);
            }
            enabled && interactive && resp.clicked
        };

        if btn(ui, &mut x, "tb_new", "New", 42.0, false, true) {
            self.request_new_doc();
        }
        if btn(ui, &mut x, "tb_open", "Open", 48.0, false, true) {
            self.request_open_dialog();
        }
        if btn(ui, &mut x, "tb_save", "Save", 46.0, false, true) {
            self.trigger_save(false, SaveFollowUp::None);
        }
        if btn(ui, &mut x, "tb_saveas", "Save As", 60.0, false, true) {
            self.trigger_save(true, SaveFollowUp::None);
        }

        // Divider
        ui.painter().vline(x + 2.0, y + 3.0, h - 6.0, colors.line);
        x += 8.0;

        if btn(
            ui,
            &mut x,
            "tb_undo",
            "Undo",
            46.0,
            false,
            self.canvas.can_undo() || self.selection.is_some(),
        ) {
            self.undo();
        }
        if btn(
            ui,
            &mut x,
            "tb_redo",
            "Redo",
            46.0,
            false,
            self.canvas.can_redo(),
        ) {
            self.redo();
        }

        ui.painter().vline(x + 2.0, y + 3.0, h - 6.0, colors.line);
        x += 8.0;

        if btn(ui, &mut x, "tb_resize", "Resize", 54.0, false, true) {
            self.open_resize_dialog(false);
        }
        if btn(ui, &mut x, "tb_rotl", "Rot L", 44.0, false, true) {
            self.rotate_ccw();
        }
        if btn(ui, &mut x, "tb_rotr", "Rot R", 44.0, false, true) {
            self.rotate_cw();
        }
        if btn(ui, &mut x, "tb_fliph", "Flip H", 48.0, false, true) {
            self.flip_h();
        }
        if btn(ui, &mut x, "tb_flipv", "Flip V", 48.0, false, true) {
            self.flip_v();
        }
        if btn(ui, &mut x, "tb_invert", "Invert", 48.0, false, true) {
            self.invert();
        }

        ui.painter().vline(x + 2.0, y + 3.0, h - 6.0, colors.line);
        x += 8.0;

        if btn(
            ui,
            &mut x,
            "tb_zout",
            "-",
            26.0,
            false,
            self.zoom > ZOOM_MIN,
        ) {
            self.zoom_step(-1, None);
        }
        let zlabel = format!("{}%", round_f32(self.zoom * 100.0));
        if btn(
            ui,
            &mut x,
            "tb_z100",
            &zlabel,
            48.0,
            (self.zoom - 1.0).abs() < 0.01,
            true,
        ) {
            self.apply_zoom_at(1.0, None);
        }
        if btn(ui, &mut x, "tb_zin", "+", 26.0, false, self.zoom < ZOOM_MAX) {
            self.zoom_step(1, None);
        }
        if btn(ui, &mut x, "tb_zfit", "Fit", 34.0, false, true) {
            self.fit_to_viewport();
        }
        if btn(
            ui,
            &mut x,
            "tb_grid",
            "Grid",
            42.0,
            self.config.show_grid,
            true,
        ) {
            self.config.show_grid = !self.config.show_grid;
            self.persist_config();
        }
    }

    fn draw_options_bar(&mut self, ui: &mut Ui<'_>, rect: RectF) {
        let colors = *ui.colors();
        let fonts = *ui.fonts();
        ui.painter().fill_rect(rect, colors.surface);
        ui.painter()
            .hline(rect.x, rect.bottom() - 1.0, rect.w, colors.line);

        let mut x = rect.x + 10.0;
        let y = rect.y + 5.0;
        let h = 24.0;

        // Active tool pill label
        let mut t_st = fonts.caption;
        t_st.color = colors.text2.premultiplied();
        let t_lbl = format!("{} ({}):", self.tool.label(), self.tool.shortcut_hint());
        ui.painter().text(Point::new(x, y + 4.0), &t_lbl, t_st);
        x += ui.measure_text(&t_lbl, t_st).w + 10.0;

        let interactive = self.dialog == ActiveDialog::None;
        let draw_small_btn =
            |ui: &mut Ui<'_>, id: &str, text: &str, rx: f32, rw: f32, active: bool| -> bool {
                let r = RectF::new(rx, y, rw, h);
                let wid = ui.make_id(id);
                let resp = ui.interact(wid, r, interactive);
                ui.record_widget(wid, "button", text, r);
                let bg = if active {
                    colors.accent_soft
                } else if resp.hovered {
                    colors.hover
                } else {
                    colors.surface2
                };
                ui.painter().fill_round_rect(r, 5.0, bg);
                ui.painter().stroke_round_rect(
                    r,
                    5.0,
                    1.0,
                    if active { colors.accent } else { colors.line },
                );
                let mut st = fonts.caption;
                st.color = if active {
                    colors.accent_text.premultiplied()
                } else {
                    colors.text.premultiplied()
                };
                let tw = ui.measure_text(text, st).w;
                ui.painter()
                    .text(Point::new(r.x + (r.w - tw) * 0.5, r.y + 4.0), text, st);
                if resp.hovered && interactive {
                    ui.set_pointer(PointerShape::Hand);
                }
                interactive && resp.clicked
            };

        match self.tool {
            Tool::Pencil | Tool::Brush | Tool::Eraser => {
                let sz = format!("Size {} px", self.config.brush_size);
                ui.painter().text(Point::new(x, y + 4.0), &sz, t_st);
                x += ui.measure_text(&sz, t_st).w + 6.0;
                if draw_small_btn(ui, "opt_sz_m", "-", x, 24.0, false) {
                    let next = self
                        .config
                        .brush_size
                        .saturating_sub(if self.config.brush_size > 10 { 2 } else { 1 })
                        .max(1);
                    self.config.brush_size = next;
                }
                x += 28.0;
                if draw_small_btn(ui, "opt_sz_p", "+", x, 24.0, false) {
                    let next = (self.config.brush_size
                        + if self.config.brush_size >= 10 { 2 } else { 1 })
                    .min(64);
                    self.config.brush_size = next;
                }
                x += 36.0;
                if matches!(self.tool, Tool::Brush | Tool::Eraser) {
                    let pct = round_f32(self.config.brush_softness * 100.0);
                    let sl = format!("Soft {pct}%");
                    ui.painter().text(Point::new(x, y + 4.0), &sl, t_st);
                    x += ui.measure_text(&sl, t_st).w + 6.0;
                    if draw_small_btn(ui, "opt_soft_m", "-", x, 24.0, false) {
                        self.config.brush_softness = (self.config.brush_softness - 0.15).max(0.0);
                    }
                    x += 28.0;
                    if draw_small_btn(ui, "opt_soft_p", "+", x, 24.0, false) {
                        self.config.brush_softness = (self.config.brush_softness + 0.15).min(1.0);
                    }
                }
            }
            Tool::Bucket => {
                let tl = format!("Tolerance {}", self.config.fill_tolerance);
                ui.painter().text(Point::new(x, y + 4.0), &tl, t_st);
                x += ui.measure_text(&tl, t_st).w + 6.0;
                if draw_small_btn(ui, "opt_tol_m", "-", x, 24.0, false) {
                    self.config.fill_tolerance = self.config.fill_tolerance.saturating_sub(6);
                }
                x += 28.0;
                if draw_small_btn(ui, "opt_tol_p", "+", x, 24.0, false) {
                    self.config.fill_tolerance =
                        self.config.fill_tolerance.saturating_add(6).min(128);
                }
            }
            Tool::Line | Tool::Rectangle | Tool::RoundedRect | Tool::Ellipse | Tool::Polygon => {
                let wl = format!("Width {} px", self.config.brush_size);
                ui.painter().text(Point::new(x, y + 4.0), &wl, t_st);
                x += ui.measure_text(&wl, t_st).w + 6.0;
                if draw_small_btn(ui, "opt_w_m", "-", x, 24.0, false) {
                    self.config.brush_size = self.config.brush_size.saturating_sub(1).max(1);
                }
                x += 28.0;
                if draw_small_btn(ui, "opt_w_p", "+", x, 24.0, false) {
                    self.config.brush_size = (self.config.brush_size + 1).min(32);
                }
                x += 34.0;
                if self.tool != Tool::Line {
                    if draw_small_btn(
                        ui,
                        "opt_sm_out",
                        "Outline",
                        x,
                        54.0,
                        self.shape_mode == ShapeMode::Outline,
                    ) {
                        self.shape_mode = ShapeMode::Outline;
                    }
                    x += 58.0;
                    if draw_small_btn(
                        ui,
                        "opt_sm_fill",
                        "Fill",
                        x,
                        38.0,
                        self.shape_mode == ShapeMode::Filled,
                    ) {
                        self.shape_mode = ShapeMode::Filled;
                    }
                    x += 42.0;
                    if draw_small_btn(
                        ui,
                        "opt_sm_both",
                        "Both",
                        x,
                        42.0,
                        self.shape_mode == ShapeMode::Both,
                    ) {
                        self.shape_mode = ShapeMode::Both;
                    }
                    x += 50.0;
                }
                if self.tool == Tool::RoundedRect {
                    let rl = format!("R {} px", self.config.corner_radius);
                    ui.painter().text(Point::new(x, y + 4.0), &rl, t_st);
                    x += ui.measure_text(&rl, t_st).w + 6.0;
                    if draw_small_btn(ui, "opt_rad_m", "-", x, 24.0, false) {
                        self.config.corner_radius =
                            self.config.corner_radius.saturating_sub(4).max(2);
                    }
                    x += 28.0;
                    if draw_small_btn(ui, "opt_rad_p", "+", x, 24.0, false) {
                        self.config.corner_radius = (self.config.corner_radius + 4).min(64);
                    }
                }
                if self.tool == Tool::Polygon && !self.polygon_points.is_empty() {
                    if draw_small_btn(ui, "opt_poly_close", "Finish", x, 52.0, true) {
                        self.finish_polygon(false);
                    }
                    x += 56.0;
                    if draw_small_btn(ui, "opt_poly_clr", "Clear", x, 46.0, false) {
                        self.polygon_points.clear();
                    }
                }
            }
            Tool::Text => {
                let fl = format!("{} px", self.config.text_size);
                ui.painter().text(Point::new(x, y + 4.0), &fl, t_st);
                x += ui.measure_text(&fl, t_st).w + 6.0;
                if draw_small_btn(ui, "opt_ts_m", "-", x, 24.0, false) {
                    self.config.text_size = self.config.text_size.saturating_sub(4).max(10);
                }
                x += 28.0;
                if draw_small_btn(ui, "opt_ts_p", "+", x, 24.0, false) {
                    self.config.text_size = (self.config.text_size + 4).min(96);
                }
                x += 34.0;
                let tf_r = RectF::new(x, y - 1.0, 180.0, 26.0);
                if interactive {
                    ui.with_rect(tf_r, StackLayout::row(0.0), |ui| {
                        ui.text_field_with(
                            "paint_text_input",
                            &mut self.text_draft,
                            &TextFieldOptions {
                                placeholder: "Type text, then click canvas...",
                                ..TextFieldOptions::default()
                            },
                        );
                    });
                } else {
                    ui.painter().fill_round_rect(tf_r, 5.0, colors.surface2);
                    ui.painter().stroke_round_rect(tf_r, 5.0, 1.0, colors.line);
                }
                x += 186.0;
                if self.text_anchor.is_some()
                    && draw_small_btn(ui, "opt_text_stamp", "Stamp", x, 52.0, true)
                    && let Some((tx, ty)) = self.text_anchor.take()
                {
                    let txt = self.text_draft.clone();
                    let fonts_ref = ui.font_set();
                    self.stamp_text_with_fonts(tx, ty, &txt, fonts_ref);
                }
            }
            Tool::Picker => {
                ui.painter().text(
                    Point::new(x, y + 4.0),
                    "Click to sample primary color, right-click for secondary.",
                    t_st,
                );
            }
            Tool::Select => {
                if draw_small_btn(ui, "opt_sel_copy", "Copy", x, 46.0, false) {
                    self.copy_selection();
                }
                x += 50.0;
                if draw_small_btn(ui, "opt_sel_paste", "Paste", x, 48.0, false) {
                    self.paste_selection();
                }
                x += 52.0;
                if draw_small_btn(
                    ui,
                    "opt_sel_crop",
                    "Crop",
                    x,
                    46.0,
                    self.selection.is_some(),
                ) {
                    self.crop_to_selection();
                }
                x += 50.0;
                if draw_small_btn(ui, "opt_sel_clr", "Clear", x, 46.0, false) {
                    self.delete_selection();
                }
            }
        }

        // Right-aligned controls: BG transparency indicator, Swap, Color dialog button.
        let mut rx = rect.right() - 10.0;
        rx -= 62.0;
        if draw_small_btn(ui, "opt_color_dlg", "Colors...", rx, 62.0, false) {
            self.open_color_dialog(false);
        }
        rx -= 48.0;
        if draw_small_btn(ui, "opt_swap_col", "Swap", rx, 44.0, false) {
            self.swap_colors();
        }
        rx -= 92.0;
        let bg_lbl = if self.transparent_bg {
            "BG: Transp"
        } else {
            "BG: Solid"
        };
        if draw_small_btn(ui, "opt_bg_mode", bg_lbl, rx, 86.0, self.transparent_bg) {
            self.transparent_bg = !self.transparent_bg;
            self.config.transparent_bg = self.transparent_bg;
            self.persist_config();
        }
    }

    fn draw_tool_rail(&mut self, ui: &mut Ui<'_>, rect: RectF) {
        let colors = *ui.colors();
        ui.painter().fill_rect(rect, colors.surface2);
        ui.painter()
            .vline(rect.right() - 1.0, rect.y, rect.h, colors.line);

        let interactive = self.dialog == ActiveDialog::None;
        let mut y = rect.y + 6.0;
        for tool in Tool::ALL {
            let r = RectF::new(rect.x + 5.0, y, 36.0, 29.0);
            y += 31.0;
            let wid = ui.make_id(("tool_btn", tool.label()));
            let resp = ui.interact(wid, r, interactive);
            ui.record_widget(wid, "tool_button", tool.label(), r);
            let active = self.tool == tool;
            let bg = if active {
                colors.accent_soft
            } else if resp.hovered {
                colors.hover
            } else {
                Color::TRANSPARENT
            };
            if bg.a > 0 {
                ui.painter().fill_round_rect(r, 6.0, bg);
            }
            if active {
                ui.painter().stroke_round_rect(r, 6.0, 1.0, colors.accent);
            }
            let icon_col = if active {
                colors.accent_text
            } else {
                colors.text
            };
            let ir = RectF::new(r.x + 10.0, r.y + 6.0, 16.0, 16.0);
            match tool {
                Tool::Pencil => ui.painter().icon("pencil", ir, icon_col),
                Tool::Brush => ui.painter().icon("brush", ir, icon_col),
                Tool::Eraser => ui.painter().icon("eraser", ir, icon_col),
                Tool::Bucket => ui.painter().icon("bucket", ir, icon_col),
                Tool::Line => ui.painter().icon("line", ir, icon_col),
                Tool::Rectangle => ui.painter().icon("rectangle", ir, icon_col),
                Tool::RoundedRect => {
                    ui.painter().stroke_round_rect(
                        RectF::new(ir.x + 1.5, ir.y + 2.5, ir.w - 3.0, ir.h - 5.0),
                        4.0,
                        1.75,
                        icon_col,
                    );
                }
                Tool::Ellipse => ui.painter().icon("ellipse", ir, icon_col),
                Tool::Polygon => {
                    // Clean 5-vertex pentagon icon matching 1.75px stroke weight.
                    let pts = [
                        Point::new(ir.x + 8.0, ir.y + 1.5),
                        Point::new(ir.x + 14.5, ir.y + 6.5),
                        Point::new(ir.x + 12.0, ir.y + 14.5),
                        Point::new(ir.x + 4.0, ir.y + 14.5),
                        Point::new(ir.x + 1.5, ir.y + 6.5),
                    ];
                    for i in 0..5 {
                        ui.painter().line(pts[i], pts[(i + 1) % 5], 1.75, icon_col);
                    }
                }
                Tool::Text => ui.painter().icon("text", ir, icon_col),
                Tool::Picker => ui.painter().icon("picker", ir, icon_col),
                Tool::Select => ui.painter().icon("crop", ir, icon_col),
            }
            if resp.hovered && interactive {
                ui.set_pointer(PointerShape::Hand);
            }
            if interactive && resp.clicked {
                self.set_tool(tool);
            }
        }

        // Overlapping primary & secondary color wells at bottom of tool rail.
        let wells_y = (rect.bottom() - 44.0).max(y + 8.0);
        let sec_r = RectF::new(rect.x + 17.0, wells_y + 13.0, 22.0, 22.0);
        let pri_r = RectF::new(rect.x + 7.0, wells_y + 3.0, 22.0, 22.0);

        let sec_id = ui.make_id("rail_secondary_color");
        let sec_resp = ui.interact(sec_id, sec_r, interactive);
        ui.record_widget(sec_id, "swatch", "Secondary Color", sec_r);
        ui.painter()
            .fill_round_rect(sec_r, 4.0, argb_to_color(self.config.secondary_color));
        ui.painter().stroke_round_rect(sec_r, 4.0, 1.5, colors.line);

        let pri_id = ui.make_id("rail_primary_color");
        let pri_resp = ui.interact(pri_id, pri_r, interactive);
        ui.record_widget(pri_id, "swatch", "Primary Color", pri_r);
        ui.painter()
            .fill_round_rect(pri_r, 4.0, argb_to_color(self.config.primary_color));
        ui.painter().stroke_round_rect(pri_r, 4.0, 1.5, colors.text);

        if interactive && pri_resp.clicked {
            self.open_color_dialog(false);
        } else if interactive && sec_resp.clicked {
            self.open_color_dialog(true);
        }
    }

    fn draw_palette_bar(&mut self, ui: &mut Ui<'_>, rect: RectF) {
        let colors = *ui.colors();
        ui.painter().fill_rect(rect, colors.surface2);
        ui.painter().hline(rect.x, rect.y, rect.w, colors.line);

        let interactive = self.dialog == ActiveDialog::None;
        let mut x = rect.x + 10.0;
        let y = rect.y + 6.0;
        let sw = 22.0;
        let sh = 22.0;

        for (i, &argb) in PALETTE_COLORS.iter().enumerate() {
            if x + sw > rect.right() - 10.0 {
                break;
            }
            let r = RectF::new(x, y, sw, sh);
            x += sw + 4.0;
            let wid = ui.make_id(("pal_swatch", i as u64));
            let resp = ui.interact(wid, r, interactive);
            ui.painter().fill_round_rect(r, 4.0, argb_to_color(argb));
            let sel = argb == self.config.primary_color;
            ui.painter().stroke_round_rect(
                r,
                4.0,
                if sel { 2.0 } else { 1.0 },
                if sel { colors.accent } else { colors.line },
            );
            if resp.hovered && interactive {
                ui.set_pointer(PointerShape::Hand);
            }
            if interactive && resp.clicked {
                self.set_primary_color(argb);
            } else if interactive && resp.secondary_clicked {
                self.set_secondary_color(argb);
            }
        }

        if !self.config.recent_colors.is_empty() && x + 36.0 < rect.right() {
            ui.painter().vline(x + 2.0, y + 2.0, sh - 4.0, colors.line);
            x += 10.0;
            let recents = self.config.recent_colors.clone();
            for (i, argb) in recents.into_iter().enumerate() {
                if x + sw > rect.right() - 10.0 {
                    break;
                }
                let r = RectF::new(x, y, sw, sh);
                x += sw + 4.0;
                let wid = ui.make_id(("recent_swatch", i as u64));
                let resp = ui.interact(wid, r, interactive);
                ui.painter().fill_round_rect(r, 4.0, argb_to_color(argb));
                ui.painter().stroke_round_rect(r, 4.0, 1.0, colors.line);
                if interactive && resp.clicked {
                    self.set_primary_color(argb);
                } else if interactive && resp.secondary_clicked {
                    self.set_secondary_color(argb);
                }
            }
        }
    }

    fn draw_status_bar(&mut self, ui: &mut Ui<'_>, rect: RectF) {
        let colors = *ui.colors();
        let fonts = *ui.fonts();
        ui.painter().fill_rect(rect, colors.surface2);
        ui.painter().hline(rect.x, rect.y, rect.w, colors.line);

        let mut st = fonts.caption;
        st.color = colors.text2.premultiplied();

        let name = self
            .file_path
            .as_deref()
            .map(basename)
            .unwrap_or_else(|| String::from("Untitled"));
        let dirty_mark = if self.dirty { " *" } else { "" };
        let coord_str = match self.pointer_canvas {
            Some((cx, cy)) => format!(" | {}, {}", cx, cy),
            None => String::new(),
        };
        let sel_str = match &self.selection {
            Some(s) => format!(" | Sel {}x{}", s.rect.w, s.rect.h),
            None => String::new(),
        };
        let left = format!(
            "{name}{dirty_mark} | {} x {} px{coord_str}{sel_str}",
            self.canvas.width(),
            self.canvas.height()
        );
        ui.painter()
            .text(Point::new(rect.x + 10.0, rect.y + 5.0), &left, st);

        let stats = self.canvas.history_stats();
        let right = if self.worker.is_busy() {
            String::from("Working...")
        } else {
            format!(
                "Undo {} ({} KiB / {} MiB) | {}%",
                stats.undo_len,
                stats.bytes_used / 1024,
                stats.budget_bytes / (1024 * 1024),
                round_f32(self.zoom * 100.0)
            )
        };
        let rw = ui.measure_text(&right, st).w;
        ui.painter().text(
            Point::new(rect.right() - rw - 10.0, rect.y + 5.0),
            &right,
            st,
        );
    }

    fn draw_viewport(&mut self, ui: &mut Ui<'_>, vp: RectF) {
        self.last_viewport_rect = vp;
        if self.fit_on_next_frame {
            self.fit_to_viewport();
        }

        let colors = *ui.colors();
        let dark = colors.surface.r < 128;
        ui.painter().fill_rect(vp, colors.surface3);

        let vp_id = ui.make_id("paint_canvas_viewport");
        let resp = ui.interact(vp_id, vp, self.dialog == ActiveDialog::None);
        ui.record_widget(vp_id, "canvas", "Canvas", vp);

        // Pointer interaction on canvas viewport.
        if self.dialog == ActiveDialog::None {
            let ptr = ui.input().pointer;
            let scroll = ptr.scroll_delta;
            if resp.hovered {
                if let Some(pos) = ptr.pos {
                    let (cx, cy) = self.screen_to_canvas(pos, vp);
                    let ix = floor_f32(cx);
                    let iy = floor_f32(cy);
                    if ix >= 0
                        && iy >= 0
                        && ix < self.canvas.width() as i32
                        && iy < self.canvas.height() as i32
                    {
                        self.pointer_canvas = Some((ix, iy));
                    } else {
                        self.pointer_canvas = None;
                    }
                    if scroll.y.abs() > 0.01 {
                        let dir = if scroll.y > 0.0 { 1 } else { -1 };
                        self.zoom_step(dir, Some(pos));
                    }
                }
                ui.set_pointer(if self.space_pan_active {
                    PointerShape::Move
                } else {
                    PointerShape::Crosshair
                });
            } else if matches!(self.drag, DragMode::None) {
                self.pointer_canvas = None;
            }

            self.handle_canvas_pointer(ui, vp, resp.hovered);
        }

        // Compute visible intersection of canvas screen rect with viewport.
        let cr = self.canvas_screen_rect(vp);
        let vis_x0 = cr.x.max(vp.x);
        let vis_y0 = cr.y.max(vp.y);
        let vis_x1 = cr.right().min(vp.right());
        let vis_y1 = cr.bottom().min(vp.bottom());

        ui.with_clip_rect(vp, |ui| {
            if vis_x1 > vis_x0 && vis_y1 > vis_y0 {
                let dst_w = (round_f32(vis_x1 - vis_x0)).max(1) as u32;
                let dst_h = (round_f32(vis_y1 - vis_y0)).max(1) as u32;
                let src_origin_x = (vis_x0 - cr.x) / self.zoom;
                let src_origin_y = (vis_y0 - cr.y) / self.zoom;

                let force_full = matches!(self.drag, DragMode::SelectMove { .. });
                let img = self.viewport_cache.sync(
                    &mut self.canvas,
                    dst_w,
                    dst_h,
                    self.zoom,
                    src_origin_x,
                    src_origin_y,
                    self.config.show_grid,
                    dark,
                    self.selection.as_ref(),
                    force_full,
                );
                ui.painter()
                    .image(RectF::new(vis_x0, vis_y0, dst_w as f32, dst_h as f32), img);
            }

            // Crisp 1px frame around canvas boundaries.
            ui.painter().stroke_rect(cr, 1.0, colors.line);

            // Live preview overlays (shapes, polygon vertices, selection marquee, text anchor).
            self.draw_live_overlays(ui, vp);
        });

        // Notice banner floating at top-center of viewport if active.
        if let Some(notice) = &self.notice {
            let fonts = *ui.fonts();
            let mut st = fonts.caption;
            st.color = if notice.is_error {
                colors.danger_text.premultiplied()
            } else {
                colors.text.premultiplied()
            };
            let tw = ui.measure_text(&notice.text, st).w;
            let bw = (tw + 32.0).min(vp.w - 24.0);
            let br = RectF::new(vp.x + (vp.w - bw) * 0.5, vp.y + 10.0, bw, 28.0);
            ui.painter().fill_round_rect(
                br,
                8.0,
                if notice.is_error {
                    colors.danger_soft
                } else {
                    colors.surface
                },
            );
            ui.painter().stroke_round_rect(
                br,
                8.0,
                1.0,
                if notice.is_error {
                    colors.danger
                } else {
                    colors.line
                },
            );
            ui.painter()
                .text(Point::new(br.x + 12.0, br.y + 6.0), &notice.text, st);
        }
    }

    fn handle_canvas_pointer(&mut self, ui: &mut Ui<'_>, vp: RectF, hovered: bool) {
        let ptr = ui.input().pointer;
        let Some(pos) = ptr.pos else {
            return;
        };

        // Start drag on button press inside viewport.
        if hovered && let Some(btn) = ptr.just_pressed {
            self.notice = None;
            if btn == PointerButton::Middle
                || (btn == PointerButton::Primary && self.space_pan_active)
            {
                self.drag = DragMode::Pan {
                    start_screen: pos,
                    start_pan: (self.pan_x, self.pan_y),
                };
                return;
            }
            if matches!(btn, PointerButton::Primary | PointerButton::Secondary) {
                let use_secondary = btn == PointerButton::Secondary;
                let (cx, cy) = self.screen_to_canvas(pos, vp);
                let ix = floor_f32(cx);
                let iy = floor_f32(cy);
                let color = if use_secondary {
                    self.config.secondary_color
                } else {
                    self.config.primary_color
                };

                match self.tool {
                    Tool::Pencil => {
                        self.commit_selection();
                        self.canvas.begin_stroke();
                        self.canvas.draw_pencil_segment(
                            ix,
                            iy,
                            ix,
                            iy,
                            self.config.brush_size,
                            color,
                        );
                        self.dirty = true;
                        self.drag = DragMode::Stroke {
                            last_canvas: (cx, cy),
                            use_secondary,
                        };
                    }
                    Tool::Brush => {
                        self.commit_selection();
                        self.canvas.begin_stroke();
                        self.canvas.draw_brush_segment(
                            cx,
                            cy,
                            cx,
                            cy,
                            self.config.brush_size,
                            self.config.brush_softness,
                            color,
                        );
                        self.dirty = true;
                        self.drag = DragMode::Stroke {
                            last_canvas: (cx, cy),
                            use_secondary,
                        };
                    }
                    Tool::Eraser => {
                        self.commit_selection();
                        self.canvas.begin_stroke();
                        self.canvas.draw_eraser_segment(
                            cx,
                            cy,
                            cx,
                            cy,
                            self.config.brush_size,
                            self.config.brush_softness,
                            self.transparent_bg,
                            self.config.secondary_color,
                        );
                        self.dirty = true;
                        self.drag = DragMode::Stroke {
                            last_canvas: (cx, cy),
                            use_secondary,
                        };
                    }
                    Tool::Bucket => {
                        self.commit_selection();
                        let r = self
                            .canvas
                            .bucket_fill(ix, iy, color, self.config.fill_tolerance);
                        if !r.is_empty() {
                            self.dirty = true;
                        }
                    }
                    Tool::Line | Tool::Rectangle | Tool::RoundedRect | Tool::Ellipse => {
                        self.commit_selection();
                        self.drag = DragMode::Shape {
                            start: (ix, iy),
                            current: (ix, iy),
                            use_secondary,
                        };
                    }
                    Tool::Polygon => {
                        self.commit_selection();
                        if use_secondary || ptr.clicks >= 2 {
                            self.finish_polygon(false);
                        } else {
                            self.polygon_points.push((ix, iy));
                        }
                    }
                    Tool::Text => {
                        self.commit_selection();
                        self.text_anchor = Some((ix, iy));
                        if !self.text_draft.is_empty() {
                            let txt = self.text_draft.clone();
                            let fonts_clone = ui.font_set();
                            self.stamp_text_with_fonts(ix, iy, &txt, fonts_clone);
                            self.text_anchor = None;
                        }
                    }
                    Tool::Picker => {
                        if let Some(sample) = self.canvas.sample_color(ix, iy) {
                            let argb = sample.to_straight_argb();
                            if use_secondary {
                                self.set_secondary_color(argb);
                            } else {
                                self.set_primary_color(argb);
                            }
                            self.set_info(format!("Picked #{:08X}.", argb));
                        }
                    }
                    Tool::Select => {
                        if let Some(sel) = &self.selection
                            && sel.rect.contains(ix, iy)
                        {
                            let grab = (ix - sel.rect.x, iy - sel.rect.y);
                            self.lift_selection();
                            self.drag = DragMode::SelectMove { grab_offset: grab };
                        } else {
                            self.commit_selection();
                            self.drag = DragMode::SelectCreate {
                                start: (ix, iy),
                                current: (ix, iy),
                            };
                        }
                    }
                }
                return;
            }
        }

        // Update active drag.
        let button_held = ptr.primary_down || ptr.secondary_down || ptr.middle_down;
        let current_drag = self.drag.clone();
        match current_drag {
            DragMode::None => {}
            DragMode::Pan {
                start_screen,
                start_pan,
            } => {
                if button_held {
                    self.pan_x = start_pan.0 + (pos.x - start_screen.x);
                    self.pan_y = start_pan.1 + (pos.y - start_screen.y);
                } else {
                    self.drag = DragMode::None;
                }
            }
            DragMode::Stroke {
                last_canvas,
                use_secondary,
            } => {
                if button_held {
                    let (cx, cy) = self.screen_to_canvas(pos, vp);
                    if (cx - last_canvas.0).abs() >= 1e-3 || (cy - last_canvas.1).abs() >= 1e-3 {
                        let color = if use_secondary {
                            self.config.secondary_color
                        } else {
                            self.config.primary_color
                        };
                        match self.tool {
                            Tool::Pencil => {
                                let (lx, ly) = (floor_f32(last_canvas.0), floor_f32(last_canvas.1));
                                let (nx, ny) = (floor_f32(cx), floor_f32(cy));
                                if nx != lx || ny != ly {
                                    self.canvas.draw_pencil_segment(
                                        lx,
                                        ly,
                                        nx,
                                        ny,
                                        self.config.brush_size,
                                        color,
                                    );
                                }
                            }
                            Tool::Brush => {
                                self.canvas.draw_brush_segment(
                                    last_canvas.0,
                                    last_canvas.1,
                                    cx,
                                    cy,
                                    self.config.brush_size,
                                    self.config.brush_softness,
                                    color,
                                );
                            }
                            Tool::Eraser => {
                                self.canvas.draw_eraser_segment(
                                    last_canvas.0,
                                    last_canvas.1,
                                    cx,
                                    cy,
                                    self.config.brush_size,
                                    self.config.brush_softness,
                                    self.transparent_bg,
                                    self.config.secondary_color,
                                );
                            }
                            _ => {}
                        }
                        self.drag = DragMode::Stroke {
                            last_canvas: (cx, cy),
                            use_secondary,
                        };
                    }
                } else {
                    self.canvas.end_stroke();
                    self.drag = DragMode::None;
                }
            }
            DragMode::Shape {
                start,
                use_secondary,
                ..
            } => {
                let (cx, cy) = self.screen_to_canvas(pos, vp);
                let cur = (floor_f32(cx), floor_f32(cy));
                if button_held {
                    self.drag = DragMode::Shape {
                        start,
                        current: cur,
                        use_secondary,
                    };
                } else {
                    let (stroke_c, fill_c) = self.shape_colors(use_secondary);
                    let r = RectI::from_corners(start.0, start.1, cur.0, cur.1);
                    match self.tool {
                        Tool::Line => {
                            let fg = if use_secondary {
                                self.config.secondary_color
                            } else {
                                self.config.primary_color
                            };
                            self.canvas.draw_line(
                                start.0,
                                start.1,
                                cur.0,
                                cur.1,
                                self.config.brush_size,
                                fg,
                            );
                        }
                        Tool::Rectangle => {
                            self.canvas
                                .draw_rect(r, self.config.brush_size, stroke_c, fill_c);
                        }
                        Tool::RoundedRect => {
                            self.canvas.draw_rounded_rect(
                                r,
                                self.config.corner_radius,
                                self.config.brush_size,
                                stroke_c,
                                fill_c,
                            );
                        }
                        Tool::Ellipse => {
                            self.canvas
                                .draw_ellipse(r, self.config.brush_size, stroke_c, fill_c);
                        }
                        _ => {}
                    }
                    self.dirty = true;
                    self.drag = DragMode::None;
                }
            }
            DragMode::SelectCreate { start, .. } => {
                let (cx, cy) = self.screen_to_canvas(pos, vp);
                let cur = (floor_f32(cx), floor_f32(cy));
                if button_held {
                    self.drag = DragMode::SelectCreate {
                        start,
                        current: cur,
                    };
                } else {
                    let r = RectI::from_corners(start.0, start.1, cur.0, cur.1)
                        .clamp_to(self.canvas.width(), self.canvas.height());
                    if r.w >= 2 && r.h >= 2 {
                        self.selection = Some(ActiveSelection {
                            rect: r,
                            floating: None,
                            source_hole: None,
                        });
                    }
                    self.drag = DragMode::None;
                }
            }
            DragMode::SelectMove { grab_offset } => {
                if button_held {
                    let (cx, cy) = self.screen_to_canvas(pos, vp);
                    if let Some(sel) = self.selection.as_mut() {
                        sel.rect.x = floor_f32(cx) - grab_offset.0;
                        sel.rect.y = floor_f32(cy) - grab_offset.1;
                        self.viewport_cache.invalidate();
                    }
                } else {
                    self.drag = DragMode::None;
                }
            }
        }
    }

    fn finish_polygon(&mut self, use_secondary: bool) {
        if self.polygon_points.len() >= 2 {
            let pts = core::mem::take(&mut self.polygon_points);
            let (stroke_c, fill_c) = self.shape_colors(use_secondary);
            self.canvas
                .draw_polygon(&pts, self.config.brush_size, stroke_c, fill_c);
            self.dirty = true;
        } else {
            self.polygon_points.clear();
        }
    }

    fn draw_live_overlays(&self, ui: &mut Ui<'_>, vp: RectF) {
        let colors = *ui.colors();
        let accent = colors.accent;

        match &self.drag {
            DragMode::Shape { start, current, .. } => {
                let p0 = self.canvas_to_screen(start.0 as f32 + 0.5, start.1 as f32 + 0.5, vp);
                let p1 = self.canvas_to_screen(current.0 as f32 + 0.5, current.1 as f32 + 0.5, vp);
                if self.tool == Tool::Line {
                    ui.painter().line(p0, p1, 1.5, accent);
                } else {
                    let r = RectI::from_corners(start.0, start.1, current.0, current.1);
                    let tl = self.canvas_to_screen(r.x as f32, r.y as f32, vp);
                    let sr = RectF::new(tl.x, tl.y, r.w as f32 * self.zoom, r.h as f32 * self.zoom);
                    if self.tool == Tool::RoundedRect {
                        ui.painter().stroke_round_rect(
                            sr,
                            (self.config.corner_radius as f32) * self.zoom,
                            1.5,
                            accent,
                        );
                    } else {
                        ui.painter().stroke_rect(sr, 1.5, accent);
                    }
                }
            }
            DragMode::SelectCreate { start, current } => {
                let r = RectI::from_corners(start.0, start.1, current.0, current.1);
                let tl = self.canvas_to_screen(r.x as f32, r.y as f32, vp);
                let sr = RectF::new(tl.x, tl.y, r.w as f32 * self.zoom, r.h as f32 * self.zoom);
                ui.painter().stroke_rect(sr, 1.5, accent);
            }
            _ => {}
        }

        if !self.polygon_points.is_empty() {
            for i in 0..self.polygon_points.len() {
                let (x, y) = self.polygon_points[i];
                let sp = self.canvas_to_screen(x as f32 + 0.5, y as f32 + 0.5, vp);
                ui.painter()
                    .fill_rect(RectF::new(sp.x - 3.0, sp.y - 3.0, 6.0, 6.0), accent);
                if i + 1 < self.polygon_points.len() {
                    let (nx, ny) = self.polygon_points[i + 1];
                    let np = self.canvas_to_screen(nx as f32 + 0.5, ny as f32 + 0.5, vp);
                    ui.painter().line(sp, np, 1.5, accent);
                }
            }
        }

        if let Some(sel) = &self.selection {
            let tl = self.canvas_to_screen(sel.rect.x as f32, sel.rect.y as f32, vp);
            let sr = RectF::new(
                tl.x,
                tl.y,
                sel.rect.w as f32 * self.zoom,
                sel.rect.h as f32 * self.zoom,
            );
            ui.painter().stroke_rect(sr, 2.0, Color::WHITE);
            ui.painter().stroke_rect(sr, 1.0, accent);
        }

        if let Some((tx, ty)) = self.text_anchor {
            let sp = self.canvas_to_screen(tx as f32, ty as f32, vp);
            let h = (self.config.text_size as f32 * self.zoom).max(12.0);
            ui.painter().vline(sp.x, sp.y, h, accent);
        }
    }

    fn handle_shortcuts(&mut self, ui: &mut Ui<'_>) {
        if self.dialog != ActiveDialog::None {
            if ui.key_pressed(KEY_ESC) {
                self.dialog = ActiveDialog::None;
            }
            return;
        }
        // Let text input field consume plain keys when Text tool has focus on the field.
        let keys = ui.input().keys.clone();
        for kev in keys {
            if kev.code == KEY_SPACE {
                self.space_pan_active =
                    matches!(kev.action, KeyAction::Pressed | KeyAction::Repeated);
                continue;
            }
            if !matches!(kev.action, KeyAction::Pressed | KeyAction::Repeated) {
                continue;
            }
            let m = kev.modifiers;
            let text_focused = ui.focused_id().is_some();
            if m.ctrl {
                match kev.code {
                    KEY_Z if !text_focused => {
                        if m.shift {
                            self.redo();
                        } else {
                            self.undo();
                        }
                    }
                    KEY_Y if !text_focused => {
                        self.redo();
                    }
                    KEY_S => {
                        self.trigger_save(m.shift, SaveFollowUp::None);
                    }
                    KEY_O => {
                        self.request_open_dialog();
                    }
                    KEY_N => {
                        self.request_new_doc();
                    }
                    KEY_C if !text_focused => {
                        self.copy_selection();
                    }
                    KEY_V if !text_focused => {
                        self.paste_selection();
                    }
                    KEY_EQUAL => {
                        self.zoom_step(1, None);
                    }
                    KEY_MINUS => {
                        self.zoom_step(-1, None);
                    }
                    KEY_0 => {
                        self.fit_to_viewport();
                    }
                    KEY_1 => {
                        self.apply_zoom_at(1.0, None);
                    }
                    _ => {}
                }
                continue;
            }

            if !m.alt && ui.focused_id().is_none() {
                match kev.code {
                    KEY_P => self.set_tool(Tool::Pencil),
                    KEY_B => self.set_tool(Tool::Brush),
                    KEY_E => self.set_tool(Tool::Eraser),
                    KEY_G => self.set_tool(Tool::Bucket),
                    KEY_L => self.set_tool(Tool::Line),
                    KEY_U => self.set_tool(Tool::Rectangle),
                    KEY_D => self.set_tool(Tool::RoundedRect),
                    KEY_O => self.set_tool(Tool::Ellipse),
                    KEY_Y => self.set_tool(Tool::Polygon),
                    KEY_T => self.set_tool(Tool::Text),
                    KEY_I => self.set_tool(Tool::Picker),
                    KEY_M => self.set_tool(Tool::Select),
                    KEY_X => self.swap_colors(),
                    KEY_LEFTBRACE => {
                        self.config.brush_size = self.config.brush_size.saturating_sub(1).max(1);
                    }
                    KEY_RIGHTBRACE => {
                        self.config.brush_size = (self.config.brush_size + 1).min(64);
                    }
                    KEY_ENTER => {
                        if !self.polygon_points.is_empty() {
                            self.finish_polygon(false);
                        } else if self.selection.is_some() {
                            self.commit_selection();
                        }
                    }
                    KEY_ESC => {
                        self.polygon_points.clear();
                        self.commit_selection();
                        self.text_anchor = None;
                    }
                    KEY_DELETE | KEY_BACKSPACE if self.selection.is_some() => {
                        self.delete_selection();
                    }
                    _ => {}
                }
            }
        }
    }

    fn draw_dialogs(&mut self, ui: &mut Ui<'_>) {
        let current = self.dialog.clone();
        match current {
            ActiveDialog::None => {}
            ActiveDialog::NewDocument {
                mut width,
                mut height,
                mut bg_mode,
            } => {
                let mut close = false;
                let mut create = false;
                ui.dialog(
                    DialogSpec {
                        id: ui.make_id("paint_dlg_new"),
                        title: String::from("New Image"),
                        size: Size::new(360.0, 230.0),
                        modal: true,
                        native_window: false,
                    },
                    |ui| {
                        let mut wf = width as f64;
                        let mut hf = height as f64;
                        ui.number_field("Width (px)", &mut wf, 16.0, 4096.0);
                        ui.number_field("Height (px)", &mut hf, 16.0, 4096.0);
                        width = (wf as u32).clamp(16, 4096);
                        height = (hf as u32).clamp(16, 4096);
                        ui.segmented_control(&["Transparent", "White", "Secondary"], &mut bg_mode);
                        ui.row_with(StackLayout::row(8.0), |ui| {
                            if ui.button_styled("Cancel", ButtonStyle::Normal).clicked {
                                close = true;
                            }
                            if ui.button_styled("Create", ButtonStyle::Primary).clicked {
                                create = true;
                            }
                        });
                    },
                );
                if create {
                    self.config.default_width = width;
                    self.config.default_height = height;
                    self.config.transparent_bg = bg_mode == 0;
                    self.persist_config();
                    let bg_argb = if bg_mode == 2 {
                        self.config.secondary_color
                    } else {
                        0xFFFF_FFFF
                    };
                    self.new_canvas(width, height, bg_mode == 0, bg_argb);
                    self.dialog = ActiveDialog::None;
                } else if close {
                    self.dialog = ActiveDialog::None;
                } else {
                    self.dialog = ActiveDialog::NewDocument {
                        width,
                        height,
                        bg_mode,
                    };
                }
            }
            ActiveDialog::OpenFile { mut path } => {
                let result = ui.file_chooser(FileChooserMode::OpenFile, &mut path);
                match result {
                    FileChooserResult::Selected(p) => {
                        self.dialog = ActiveDialog::None;
                        self.open_path_async(p);
                    }
                    FileChooserResult::Cancelled => {
                        self.dialog = ActiveDialog::None;
                    }
                    FileChooserResult::Pending => {
                        self.dialog = ActiveDialog::OpenFile { path };
                    }
                }
            }
            ActiveDialog::SaveFile {
                mut path,
                mut format,
                mut jpeg_quality,
                follow_up,
            } => {
                let mut cancel = false;
                let mut do_save = false;
                let formats = [Format::Png, Format::Jpeg, Format::Bmp, Format::Qoi];
                let mut fmt_idx = formats.iter().position(|&f| f == format).unwrap_or(0);
                ui.dialog(
                    DialogSpec {
                        id: ui.make_id("paint_dlg_save"),
                        title: String::from("Save Image"),
                        size: Size::new(480.0, 260.0),
                        modal: true,
                        native_window: false,
                    },
                    |ui| {
                        ui.text_field_with(
                            "paint_save_path",
                            &mut path,
                            &TextFieldOptions {
                                placeholder: "/home/user/drawing.png",
                                ..TextFieldOptions::default()
                            },
                        );
                        ui.segmented_control(&["PNG", "JPEG", "BMP", "QOI"], &mut fmt_idx);
                        format = formats[fmt_idx.min(3)];
                        if format == Format::Jpeg {
                            let mut qf = jpeg_quality as f32;
                            ui.slider("JPEG Quality", &mut qf, 40.0, 100.0);
                            jpeg_quality = (qf as u8).clamp(40, 100);
                        }
                        ui.row_with(StackLayout::row(8.0), |ui| {
                            if ui.button_styled("Cancel", ButtonStyle::Normal).clicked {
                                cancel = true;
                            }
                            if ui.button_styled("Save", ButtonStyle::Primary).clicked {
                                do_save = true;
                            }
                        });
                    },
                );
                if do_save {
                    let trimmed = path.trim();
                    if trimmed.is_empty() {
                        self.set_error(String::from("Please enter a destination file path."));
                        return;
                    }
                    let final_path = ensure_extension(trimmed, format);
                    self.config.jpeg_quality = jpeg_quality;
                    self.persist_config();
                    self.dialog = ActiveDialog::None;
                    let img = self.canvas.to_image();
                    let doc_gen = self.doc_gen;
                    let edit_gen = self.canvas.generation();
                    self.worker.submit(IoTask::Save {
                        path: final_path,
                        format,
                        jpeg_quality,
                        image: img,
                        doc_gen,
                        edit_gen,
                        follow_up,
                    });
                } else if cancel {
                    self.dialog = ActiveDialog::None;
                } else {
                    self.dialog = ActiveDialog::SaveFile {
                        path,
                        format,
                        jpeg_quality,
                        follow_up,
                    };
                }
            }
            ActiveDialog::ColorPicker {
                editing_secondary,
                mut color,
                mut alpha,
            } => {
                let mut cancel = false;
                let mut apply = false;
                let title = if editing_secondary {
                    "Secondary Color"
                } else {
                    "Primary Color"
                };
                ui.dialog(
                    DialogSpec {
                        id: ui.make_id("paint_dlg_color"),
                        title: String::from(title),
                        size: Size::new(360.0, 340.0),
                        modal: true,
                        native_window: false,
                    },
                    |ui| {
                        ui.color_picker("Color", &mut color);
                        let mut af = alpha as f32;
                        ui.slider("Opacity", &mut af, 0.0, 255.0);
                        alpha = (af as u8).clamp(0, 255);
                        let hex = format!(
                            "#{:02X}{:02X}{:02X}{:02X}",
                            alpha, color.r, color.g, color.b
                        );
                        ui.caption(&hex);
                        ui.row_with(StackLayout::row(8.0), |ui| {
                            if ui.button_styled("Cancel", ButtonStyle::Normal).clicked {
                                cancel = true;
                            }
                            if ui.button_styled("Apply", ButtonStyle::Primary).clicked {
                                apply = true;
                            }
                        });
                    },
                );
                if apply {
                    let argb = ((alpha as u32) << 24)
                        | ((color.r as u32) << 16)
                        | ((color.g as u32) << 8)
                        | (color.b as u32);
                    self.config.record_recent_color(argb);
                    if editing_secondary {
                        self.set_secondary_color(argb);
                    } else {
                        self.set_primary_color(argb);
                    }
                    self.dialog = ActiveDialog::None;
                } else if cancel {
                    self.dialog = ActiveDialog::None;
                } else {
                    self.dialog = ActiveDialog::ColorPicker {
                        editing_secondary,
                        color,
                        alpha,
                    };
                }
            }
            ActiveDialog::Resize {
                mut is_canvas,
                mut width,
                mut height,
                mut lock_aspect,
                mut smooth,
                mut anchor,
            } => {
                let mut cancel = false;
                let mut apply = false;
                let mut mode_idx = if is_canvas { 1 } else { 0 };
                let prev_w = width;
                let prev_h = height;
                let aspect = (self.canvas.width() as f64) / (self.canvas.height().max(1) as f64);

                ui.dialog(
                    DialogSpec {
                        id: ui.make_id("paint_dlg_resize"),
                        title: String::from("Resize Image or Canvas"),
                        size: Size::new(380.0, 300.0),
                        modal: true,
                        native_window: false,
                    },
                    |ui| {
                        ui.segmented_control(&["Resize Image", "Resize Canvas"], &mut mode_idx);
                        is_canvas = mode_idx == 1;
                        let mut wf = width as f64;
                        let mut hf = height as f64;
                        ui.number_field("Width (px)", &mut wf, 1.0, 8192.0);
                        ui.number_field("Height (px)", &mut hf, 1.0, 8192.0);
                        let nw = (wf as u32).clamp(1, 8192);
                        let nh = (hf as u32).clamp(1, 8192);
                        if lock_aspect && !is_canvas {
                            if nw != prev_w {
                                width = nw;
                                height = ((nw as f64 / aspect) + 0.5).clamp(1.0, 8192.0) as u32;
                            } else if nh != prev_h {
                                height = nh;
                                width = ((nh as f64 * aspect) + 0.5).clamp(1.0, 8192.0) as u32;
                            }
                        } else {
                            width = nw;
                            height = nh;
                        }
                        if !is_canvas {
                            ui.checkbox("Lock aspect ratio", &mut lock_aspect);
                            ui.checkbox("Smooth bilinear filtering", &mut smooth);
                        } else {
                            let mut a_idx = match anchor {
                                Anchor::TopLeft => 0,
                                Anchor::Center => 1,
                                _ => 2,
                            };
                            ui.segmented_control(
                                &["Top-Left", "Center", "Bottom-Right"],
                                &mut a_idx,
                            );
                            anchor = match a_idx {
                                0 => Anchor::TopLeft,
                                1 => Anchor::Center,
                                _ => Anchor::BottomRight,
                            };
                        }
                        ui.row_with(StackLayout::row(8.0), |ui| {
                            if ui.button_styled("Cancel", ButtonStyle::Normal).clicked {
                                cancel = true;
                            }
                            if ui.button_styled("Apply", ButtonStyle::Primary).clicked {
                                apply = true;
                            }
                        });
                    },
                );
                if apply {
                    if is_canvas {
                        self.resize_canvas(width, height, anchor);
                    } else {
                        self.resize_image(width, height, smooth);
                    }
                    self.dialog = ActiveDialog::None;
                } else if cancel {
                    self.dialog = ActiveDialog::None;
                } else {
                    self.dialog = ActiveDialog::Resize {
                        is_canvas,
                        width,
                        height,
                        lock_aspect,
                        smooth,
                        anchor,
                    };
                }
            }
            ActiveDialog::UnsavedConfirm { action } => {
                let mut choice = 0u8; // 1 = cancel, 2 = discard, 3 = save
                ui.dialog(
                    DialogSpec {
                        id: ui.make_id("paint_dlg_unsaved"),
                        title: String::from("Unsaved Changes"),
                        size: Size::new(380.0, 165.0),
                        modal: true,
                        native_window: false,
                    },
                    |ui| {
                        ui.label("Your drawing has unsaved changes. Save before continuing?");
                        ui.row_with(StackLayout::row(8.0), |ui| {
                            if ui.button_styled("Cancel", ButtonStyle::Normal).clicked {
                                choice = 1;
                            }
                            if ui.button_styled("Discard", ButtonStyle::Danger).clicked {
                                choice = 2;
                            }
                            if ui.button_styled("Save", ButtonStyle::Primary).clicked {
                                choice = 3;
                            }
                        });
                    },
                );
                match choice {
                    1 => self.dialog = ActiveDialog::None,
                    2 => {
                        self.dirty = false;
                        self.dialog = ActiveDialog::None;
                        match action {
                            PendingAction::NewDoc => self.open_new_dialog(),
                            PendingAction::OpenDialog => self.request_open_dialog(),
                            PendingAction::CloseWindow => {
                                self.allow_close_now = true;
                                self.request_close_after_save = true;
                            }
                        }
                    }
                    3 => {
                        self.dialog = ActiveDialog::None;
                        let follow_up = match action {
                            PendingAction::NewDoc => SaveFollowUp::NewDoc,
                            PendingAction::OpenDialog => SaveFollowUp::OpenDialog,
                            PendingAction::CloseWindow => SaveFollowUp::CloseWindow,
                        };
                        self.trigger_save(false, follow_up);
                    }
                    _ => {}
                }
            }
        }
    }
}

impl Drop for PaintApp {
    fn drop(&mut self) {
        if self.config_dirty_ms.is_some() {
            self.config_dirty_ms = None;
            self.persist_config();
        }
    }
}

impl App for PaintApp {
    fn update(&mut self, ui: &mut Ui<'_>) {
        self.drain_worker();
        if self.worker.is_busy() {
            ui.request_repaint_after(Duration::from_millis(25));
        }
        if let Some(rem) = self.config_dirty_ms {
            let dt_ms = ui.input().dt.as_millis().min(200) as u32;
            if dt_ms >= rem {
                self.config_dirty_ms = None;
                self.persist_config();
            } else {
                self.config_dirty_ms = Some(rem - dt_ms);
                ui.request_repaint_after(Duration::from_millis(100));
            }
        }

        let win = ui.window_size();
        let w = win.w.max(320.0);
        let h = win.h.max(240.0);

        self.handle_shortcuts(ui);

        // Top toolbar & options bar.
        self.draw_toolbar(ui, RectF::new(0.0, 0.0, w, TOOLBAR_H));
        self.draw_options_bar(ui, RectF::new(0.0, TOOLBAR_H, w, OPTIONS_H));

        // Middle: left tool rail + central canvas viewport.
        let body_y = TOOLBAR_H + OPTIONS_H;
        let body_h = (h - body_y - PALETTE_H - STATUS_H).max(80.0);
        self.draw_tool_rail(ui, RectF::new(0.0, body_y, TOOL_RAIL_W, body_h));
        self.draw_viewport(
            ui,
            RectF::new(TOOL_RAIL_W, body_y, (w - TOOL_RAIL_W).max(120.0), body_h),
        );

        // Bottom: palette bar + status bar.
        self.draw_palette_bar(ui, RectF::new(0.0, h - PALETTE_H - STATUS_H, w, PALETTE_H));
        self.draw_status_bar(ui, RectF::new(0.0, h - STATUS_H, w, STATUS_H));

        // Active modal dialogs.
        self.draw_dialogs(ui);

        let title = match &self.file_path {
            Some(p) => format!(
                "{}{} - Paint",
                basename(p),
                if self.dirty { " *" } else { "" }
            ),
            None => format!("Untitled{} - Paint", if self.dirty { " *" } else { "" }),
        };
        ui.set_title(title);

        if self.request_close_after_save {
            self.request_close_after_save = false;
            ui.close_window();
        }
    }

    fn on_event(&mut self, event: &UiEvent) {
        if let UiEvent::Configure { width, height, .. } = event
            && *width >= 320.0
            && *height >= 240.0
            && ((self.config.window_width - *width).abs() >= 1.0
                || (self.config.window_height - *height).abs() >= 1.0)
        {
            self.config.window_width = *width;
            self.config.window_height = *height;
            self.config_dirty_ms = Some(400);
        }
    }

    fn on_close_requested(&mut self) -> bool {
        if self.allow_close_now || !self.dirty {
            self.persist_config();
            true
        } else {
            self.dialog = ActiveDialog::UnsavedConfirm {
                action: PendingAction::CloseWindow,
            };
            false
        }
    }
}

fn argb_to_color(argb: u32) -> Color {
    Color::rgba(
        ((argb >> 16) & 0xFF) as u8,
        ((argb >> 8) & 0xFF) as u8,
        (argb & 0xFF) as u8,
        ((argb >> 24) & 0xFF) as u8,
    )
}

fn basename(path: &str) -> String {
    let trimmed = path.trim_end_matches('/');
    match trimmed.rsplit_once('/') {
        Some((_, name)) if !name.is_empty() => String::from(name),
        _ => String::from(path),
    }
}

pub fn ensure_extension(path: &str, fmt: Format) -> String {
    let ext = fmt.extension();
    let lower = path.to_ascii_lowercase();
    let suffix = format!(".{ext}");
    if lower.ends_with(&suffix) || (fmt == Format::Jpeg && lower.ends_with(".jpeg")) {
        return String::from(path);
    }
    const KNOWN: [&str; 8] = [
        ".png", ".jpg", ".jpeg", ".bmp", ".qoi", ".gif", ".ppm", ".pnm",
    ];
    for k in KNOWN {
        if lower.ends_with(k) && path.len() > k.len() {
            let stem = &path[..path.len() - k.len()];
            return format!("{stem}.{ext}");
        }
    }
    format!("{path}.{ext}")
}
