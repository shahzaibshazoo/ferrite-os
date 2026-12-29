//! Graphical image viewer UI built on `fe-ui`.

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::time::Duration;
use fe_abi::input::{
    KEY_0, KEY_1, KEY_DELETE, KEY_END, KEY_ENTER, KEY_EQUAL, KEY_ESC, KEY_F, KEY_F11, KEY_H,
    KEY_HOME, KEY_I, KEY_LEFT, KEY_MINUS, KEY_O, KEY_PAGEDOWN, KEY_PAGEUP, KEY_Q, KEY_R, KEY_RIGHT,
    KEY_S, KEY_SPACE, KEY_T, KEY_V,
};
use fe_display::StateRequest;
use fe_gfx::{Color, Point, RectF};
use fe_image::{Format, Image};
use fe_ui::{
    App, ButtonStyle, DialogSpec, FileChooserMode, FileChooserResult, KeyAction, PointerShape,
    Proxy, Size, StackLayout, TextFieldOptions, Ui, WindowCommand,
};
use fe_ulib::path;

use crate::config::ViewerConfig;
use crate::ops::{
    MAX_ZOOM, MIN_ZOOM, Orientation, THUMB_H, THUMB_W, ZoomMode, basename, clamp_pan,
    cmp_natural_ci, compute_fit_zoom, format_bytes, list_folder_images, parent_dir,
    render_viewport_tile, resolve_absolute_path, zoom_at_pointer,
};
use crate::worker::{DecodeEvent, DecodeRequest, DecodeWorker, DecodedMedia};

const TOOLBAR_H: f32 = 42.0;
const STATUS_H: f32 = 28.0;
const THUMB_BAR_H: f32 = 84.0;
const INFO_PANEL_W: f32 = 264.0;
const MAX_CACHED_IMAGES: usize = 8;
const MAX_CACHED_BYTES: usize = 64 * 1024 * 1024;
const MAX_CACHED_THUMBS: usize = 64;

/// Command-line options passed to [`ViewerApp::new`].
#[derive(Clone, Debug, Default)]
pub struct LaunchArgs {
    /// Initial image or directory path to open on startup.
    pub initial_path: Option<String>,
    /// Start in fullscreen mode.
    pub fullscreen: bool,
    /// Start slideshow immediately.
    pub slideshow: bool,
    /// Print CLI help and exit.
    pub show_help: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ActiveDialog {
    None,
    OpenFile,
    SaveAs {
        path_input: String,
        format: Format,
        jpeg_quality: u8,
    },
    ConfirmTrash {
        path: String,
    },
}

#[derive(Clone, Debug, PartialEq)]
struct ViewportCacheKey {
    path: String,
    frame_idx: usize,
    orient: Orientation,
    zoom_bits: u32,
    pan_x_bits: u32,
    pan_y_bits: u32,
    vp_w: u32,
    vp_h: u32,
    dark_mode: bool,
}

struct ViewportCache {
    key: ViewportCacheKey,
    tile: Image,
}

/// Interactive Ferrite OS graphical image viewer application.
pub struct ViewerApp {
    config: ViewerConfig,
    config_path: String,
    home_dir: String,
    worker: DecodeWorker,
    generation: u64,

    /// Sorted sibling image paths in the current directory.
    folder_paths: Vec<String>,
    /// Index of the active image inside `folder_paths`, if any.
    current_idx: Option<usize>,
    /// Active image path being viewed or loaded.
    active_path: Option<String>,
    /// Currently displayed decoded media (still or GIF animation).
    active_media: Option<DecodedMedia>,
    /// True while the active image is decoding on the worker thread.
    loading: bool,
    /// Plain-language error message when the active image failed to load.
    load_error: Option<String>,

    /// Decoded media LRU cache keyed by path (ordered oldest -> newest).
    media_cache: Vec<DecodedMedia>,
    /// Thumbnail cache keyed by path.
    thumbs: BTreeMap<String, Option<Image>>,
    /// Paths whose thumbnails are currently queued on the worker thread.
    thumbs_in_flight: BTreeSet<String>,

    /// Active view transform & zoom state.
    orient: Orientation,
    zoom_mode: ZoomMode,
    zoom: f32,
    pan_x: f32,
    pan_y: f32,
    pan_dragging: bool,
    pan_last_pos: Option<Point>,
    last_canvas_rect: RectF,
    vp_cache: Option<ViewportCache>,

    /// GIF animation state.
    anim_frame: usize,
    anim_playing: bool,
    anim_elapsed_ms: u64,

    /// Fullscreen & slideshow state.
    fullscreen: bool,
    fullscreen_cmd_pending: Option<StateRequest>,
    slideshow_active: bool,
    slideshow_elapsed_ms: u64,

    /// Thumbnail strip horizontal scroll offset.
    thumb_scroll_x: f32,

    /// Transient status toast (text, is_error, remaining_ms).
    toast: Option<(String, bool, u64)>,

    /// Active modal dialog and reusable file chooser.
    dialog: ActiveDialog,
    open_path_input: String,

    /// Last observed window size to persist changes cleanly.
    last_win_size: (u32, u32),
    config_dirty_ms: Option<u32>,
    /// Monotonic clock snapshot from previous frame for animation/slideshow delta.
    last_frame_ms: Option<u64>,
}

impl ViewerApp {
    /// Creates a new image viewer with `config`, `launch` arguments, and optional `home_override`
    /// (for deterministic sandboxed tests).
    pub fn new(config: ViewerConfig, launch: LaunchArgs, home_override: Option<String>) -> Self {
        Self::new_with_proxy(config, launch, home_override, None)
    }

    /// Creates a new image viewer with an event-loop wakeup [`Proxy`].
    pub fn new_with_proxy(
        config: ViewerConfig,
        launch: LaunchArgs,
        home_override: Option<String>,
        proxy: Option<Proxy>,
    ) -> Self {
        let home_dir = home_override
            .unwrap_or_else(|| fe_ulib::env::var("HOME").unwrap_or_else(|_| String::from("/tmp")));
        let config_path = ViewerConfig::path_for_home(&home_dir);
        let worker = DecodeWorker::spawn(proxy);
        let open_path_input = home_dir.clone();
        let mut app = Self {
            last_win_size: (config.window_width, config.window_height),
            config_dirty_ms: None,
            config,
            config_path,
            home_dir,
            worker,
            generation: 1,
            folder_paths: Vec::new(),
            current_idx: None,
            active_path: None,
            active_media: None,
            loading: false,
            load_error: None,
            media_cache: Vec::new(),
            thumbs: BTreeMap::new(),
            thumbs_in_flight: BTreeSet::new(),
            orient: Orientation::identity(),
            zoom_mode: ZoomMode::Fit,
            zoom: 1.0,
            pan_x: 0.0,
            pan_y: 0.0,
            pan_dragging: false,
            pan_last_pos: None,
            last_canvas_rect: RectF::new(0.0, TOOLBAR_H, 1000.0, 560.0),
            vp_cache: None,
            anim_frame: 0,
            anim_playing: true,
            anim_elapsed_ms: 0,
            fullscreen: launch.fullscreen,
            fullscreen_cmd_pending: if launch.fullscreen {
                Some(StateRequest::Fullscreen)
            } else {
                None
            },
            slideshow_active: launch.slideshow,
            slideshow_elapsed_ms: 0,
            thumb_scroll_x: 0.0,
            toast: None,
            dialog: ActiveDialog::None,
            open_path_input,
            last_frame_ms: None,
        };
        if let Some(p) = launch.initial_path {
            app.open_path(&p);
        }
        app
    }

    /// Creates a viewer wired to a [`Proxy`] for waking the live event loop from the decoder thread.
    pub fn with_proxy(mut self, proxy: Proxy) -> Self {
        self.worker = DecodeWorker::spawn(Some(proxy));
        if let Some(p) = self.active_path.clone() {
            self.open_path(&p);
        }
        self
    }

    /// Opens an image file (or the first image in a directory) and scans sibling images for preloading.
    pub fn open_path(&mut self, target: &str) {
        let trimmed = target.trim();
        if trimmed.is_empty() {
            return;
        }
        let resolved = resolve_absolute_path(trimmed);
        self.generation = self.generation.wrapping_add(1);
        self.worker.clear_stale_decodes();
        self.thumbs_in_flight.clear();

        let is_dir = fe_ulib::fs::metadata(&resolved)
            .map(|m| m.is_dir())
            .unwrap_or(false);

        if is_dir {
            self.folder_paths = list_folder_images(&resolved);
            if let Some(first) = self.folder_paths.first().cloned() {
                self.select_index(0, &first);
            } else {
                self.current_idx = None;
                self.active_path = None;
                self.active_media = None;
                self.loading = false;
                self.load_error = Some(format!("No supported images found in '{trimmed}'."));
            }
            return;
        }

        let dir = parent_dir(&resolved);
        let dir_to_scan = if dir.is_empty() { "." } else { dir };
        let mut siblings = list_folder_images(dir_to_scan);
        if !siblings.iter().any(|p| p == &resolved) {
            siblings.push(resolved.clone());
            siblings
                .sort_by(|a, b| cmp_natural_ci(basename(a), basename(b)).then_with(|| a.cmp(b)));
        }
        let idx = siblings.iter().position(|p| p == &resolved).unwrap_or(0);
        self.folder_paths = siblings;
        let path_owned = self.folder_paths[idx].clone();
        self.select_index(idx, &path_owned);
    }

    fn select_index(&mut self, idx: usize, target_path: &str) {
        self.generation = self.generation.wrapping_add(1);
        self.worker.clear_stale_decodes();
        self.thumbs_in_flight.clear();
        self.current_idx = Some(idx);
        self.active_path = Some(String::from(target_path));
        self.orient = Orientation::identity();
        self.zoom_mode = ZoomMode::Fit;
        self.pan_x = 0.0;
        self.pan_y = 0.0;
        self.anim_frame = 0;
        self.anim_elapsed_ms = 0;
        self.slideshow_elapsed_ms = 0;
        self.load_error = None;
        self.vp_cache = None;

        if let Some(pos) = self.media_cache.iter().position(|m| m.path == target_path) {
            let media = self.media_cache.remove(pos);
            self.media_cache.push(media.clone());
            self.active_media = Some(media);
            self.loading = false;
            self.recompute_fit_zoom();
        } else {
            self.active_media = None;
            self.loading = true;
            self.worker.submit(DecodeRequest::Full {
                generation: self.generation,
                path: String::from(target_path),
                priority: true,
            });
        }

        self.schedule_neighbor_preloads(idx);
        self.schedule_visible_thumbnails(idx);
    }

    fn schedule_neighbor_preloads(&mut self, idx: usize) {
        let len = self.folder_paths.len();
        if len <= 1 {
            return;
        }
        let mut neighbors = Vec::new();
        if idx + 1 < len {
            neighbors.push(self.folder_paths[idx + 1].clone());
        } else {
            neighbors.push(self.folder_paths[0].clone());
        }
        if idx > 0 {
            neighbors.push(self.folder_paths[idx - 1].clone());
        } else if len > 2 {
            neighbors.push(self.folder_paths[len - 1].clone());
        }
        for nb in neighbors {
            if !self.media_cache.iter().any(|m| m.path == nb) {
                self.worker.submit(DecodeRequest::Full {
                    generation: self.generation,
                    path: nb,
                    priority: false,
                });
            }
        }
    }

    fn schedule_visible_thumbnails(&mut self, center_idx: usize) {
        let len = self.folder_paths.len();
        if len == 0 {
            return;
        }
        let start = center_idx.saturating_sub(12);
        let end = (center_idx + 13).min(len);
        for p in &self.folder_paths[start..end] {
            if !self.thumbs.contains_key(p) && self.thumbs_in_flight.insert(p.clone()) {
                self.worker.submit(DecodeRequest::Thumbnail {
                    generation: self.generation,
                    path: p.clone(),
                });
            }
        }
    }

    /// Advances to the next image in the current folder (wrapping around).
    pub fn next_image(&mut self) {
        let len = self.folder_paths.len();
        if len <= 1 {
            return;
        }
        let next = self.current_idx.map(|i| (i + 1) % len).unwrap_or(0);
        let p = self.folder_paths[next].clone();
        self.select_index(next, &p);
    }

    /// Moves to the previous image in the current folder (wrapping around).
    pub fn prev_image(&mut self) {
        let len = self.folder_paths.len();
        if len <= 1 {
            return;
        }
        let prev = self
            .current_idx
            .map(|i| {
                let cur = i.min(len - 1);
                if cur == 0 { len - 1 } else { cur - 1 }
            })
            .unwrap_or(0);
        let p = self.folder_paths[prev].clone();
        self.select_index(prev, &p);
    }

    /// Switches to fit-to-window zoom mode.
    pub fn set_fit(&mut self) {
        self.zoom_mode = ZoomMode::Fit;
        self.pan_x = 0.0;
        self.pan_y = 0.0;
        self.recompute_fit_zoom();
        self.vp_cache = None;
    }

    /// Switches to 1:1 actual pixel size.
    pub fn set_actual_size(&mut self) {
        self.zoom_mode = ZoomMode::ActualSize;
        self.zoom = 1.0;
        self.pan_x = 0.0;
        self.pan_y = 0.0;
        self.vp_cache = None;
    }

    /// Zooms by `factor` anchored at viewport point `(px, py)`.
    pub fn zoom_by_at(&mut self, factor: f32, px: f32, py: f32) {
        let target = (self.zoom * factor).clamp(MIN_ZOOM, MAX_ZOOM);
        let cx = self.last_canvas_rect.x + self.last_canvas_rect.w * 0.5;
        let cy = self.last_canvas_rect.y + self.last_canvas_rect.h * 0.5;
        let (nz, nx, ny) =
            zoom_at_pointer(self.zoom, target, self.pan_x, self.pan_y, px, py, cx, cy);
        self.zoom_mode = ZoomMode::Custom;
        self.zoom = nz;
        self.pan_x = nx;
        self.pan_y = ny;
        self.clamp_current_pan();
        self.vp_cache = None;
    }

    /// Rotates the active view 90 degrees clockwise.
    pub fn rotate_cw(&mut self) {
        self.orient.rotate_cw();
        if self.zoom_mode == ZoomMode::Fit {
            self.recompute_fit_zoom();
        } else {
            self.clamp_current_pan();
        }
        self.vp_cache = None;
    }

    /// Rotates the active view 90 degrees counter-clockwise.
    pub fn rotate_ccw(&mut self) {
        self.orient.rotate_ccw();
        if self.zoom_mode == ZoomMode::Fit {
            self.recompute_fit_zoom();
        } else {
            self.clamp_current_pan();
        }
        self.vp_cache = None;
    }

    /// Toggles horizontal flip.
    pub fn flip_horizontal(&mut self) {
        self.orient.toggle_flip_h();
        self.vp_cache = None;
    }

    /// Toggles vertical flip.
    pub fn flip_vertical(&mut self) {
        self.orient.toggle_flip_v();
        self.vp_cache = None;
    }

    /// Toggles fullscreen window state.
    pub fn toggle_fullscreen(&mut self) {
        self.fullscreen = !self.fullscreen;
        self.fullscreen_cmd_pending = Some(if self.fullscreen {
            StateRequest::Fullscreen
        } else {
            StateRequest::Restore
        });
        self.vp_cache = None;
    }

    /// Toggles slideshow playback.
    pub fn toggle_slideshow(&mut self) {
        self.slideshow_active = !self.slideshow_active;
        self.slideshow_elapsed_ms = 0;
        let msg = if self.slideshow_active {
            format!(
                "Slideshow started ({} s per picture).",
                self.config.slideshow_ms / 1000
            )
        } else {
            String::from("Slideshow paused.")
        };
        self.set_toast(msg, false);
    }

    /// Toggles the right information panel and persists the setting.
    pub fn toggle_info(&mut self) {
        self.config.show_info = !self.config.show_info;
        self.persist_config();
        self.vp_cache = None;
    }

    /// Toggles the bottom thumbnail strip and persists the setting.
    pub fn toggle_thumbnails(&mut self) {
        self.config.show_thumbnails = !self.config.show_thumbnails;
        self.persist_config();
        self.vp_cache = None;
    }

    /// Queues updating the desktop wallpaper in `~/.config/appearance.conf` on the worker thread.
    pub fn apply_as_wallpaper(&mut self) -> Result<(), String> {
        if self.active_media.is_none() {
            let e = String::from("No decoded image is currently open.");
            self.set_toast(e.clone(), true);
            return Err(e);
        }
        let Some(path) = self.active_path.clone() else {
            let e = String::from("No image is currently open.");
            self.set_toast(e.clone(), true);
            return Err(e);
        };
        self.set_toast(
            format!("Setting '{}' as wallpaper...", basename(&path)),
            false,
        );
        self.worker.submit(DecodeRequest::SetWallpaper {
            path,
            home_dir: self.home_dir.clone(),
        });
        Ok(())
    }

    /// Queues moving the active image to FreeDesktop Trash on the worker thread.
    pub fn trash_active(&mut self) -> Result<(), String> {
        let Some(target) = self.active_path.clone() else {
            let e = String::from("No image is currently open.");
            self.set_toast(e.clone(), true);
            return Err(e);
        };
        self.trash_path(target);
        Ok(())
    }

    /// Queues moving an explicit image path to FreeDesktop Trash on the worker thread.
    pub fn trash_path(&mut self, target: String) {
        self.set_toast(format!("Moving '{}' to Trash...", basename(&target)), false);
        self.worker.submit(DecodeRequest::Trash {
            path: target,
            home_dir: self.home_dir.clone(),
        });
    }

    /// Queues encoding and saving the active image on the worker thread.
    pub fn save_active_as(&mut self, dst_path: &str, format: Format) -> Result<(), String> {
        self.save_active_as_with_quality(dst_path, format, self.config.jpeg_quality)
    }

    /// Queues encoding and saving the active image with explicit `jpeg_quality` on the worker thread.
    pub fn save_active_as_with_quality(
        &mut self,
        dst_path: &str,
        format: Format,
        jpeg_quality: u8,
    ) -> Result<(), String> {
        let trimmed = dst_path.trim();
        if trimmed.is_empty() {
            let e = String::from("Please enter a destination file path.");
            self.set_toast(e.clone(), true);
            return Err(e);
        }
        let Some(ref media) = self.active_media else {
            let e = String::from("No decoded image to save.");
            self.set_toast(e.clone(), true);
            return Err(e);
        };
        let frame_img = media.frames[self.anim_frame.min(media.frames.len() - 1)]
            .image
            .clone();
        self.set_toast(format!("Saving '{}'...", basename(trimmed)), false);
        self.worker.submit(DecodeRequest::SaveAs {
            image: frame_img,
            orient: self.orient,
            dst_path: String::from(trimmed),
            format,
            jpeg_quality,
        });
        Ok(())
    }

    /// Opens the Save As dialog pre-populated for the active image.
    pub fn open_save_as_dialog(&mut self) {
        let Some(ref p) = self.active_path else {
            self.set_toast(String::from("Open an image before saving."), true);
            return;
        };
        let dir = parent_dir(p);
        let stem = basename(p)
            .rsplit_once('.')
            .map(|(s, _)| s)
            .unwrap_or_else(|| basename(p));
        let suggested = if dir.is_empty() {
            format!("{stem}_copy.png")
        } else {
            path::join(dir, &format!("{stem}_copy.png"))
        };
        self.dialog = ActiveDialog::SaveAs {
            path_input: suggested,
            format: Format::Png,
            jpeg_quality: self.config.jpeg_quality,
        };
    }

    /// Polls all pending events from the background decode worker.
    pub fn poll_worker(&mut self) {
        let events = self.worker.poll_events();
        for ev in events {
            match ev {
                DecodeEvent::Loaded { generation, media } => {
                    if generation != self.generation {
                        continue;
                    }
                    let is_active = self.active_path.as_deref() == Some(media.path.as_str());
                    self.insert_media_cache(media.clone());
                    if is_active {
                        self.active_media = Some(media);
                        self.loading = false;
                        self.load_error = None;
                        self.anim_frame = 0;
                        self.anim_elapsed_ms = 0;
                        self.recompute_fit_zoom();
                        self.vp_cache = None;
                    }
                }
                DecodeEvent::Failed {
                    generation,
                    path,
                    error,
                } => {
                    if generation != self.generation {
                        continue;
                    }
                    if self.active_path.as_deref() == Some(path.as_str()) {
                        self.active_media = None;
                        self.loading = false;
                        self.load_error = Some(error);
                        self.vp_cache = None;
                    }
                }
                DecodeEvent::Thumbnail {
                    generation,
                    path,
                    image,
                } => {
                    self.thumbs_in_flight.remove(&path);
                    if generation != self.generation {
                        continue;
                    }
                    if self.thumbs.len() >= MAX_CACHED_THUMBS
                        && let Some(first_k) = self.thumbs.keys().next().cloned()
                    {
                        self.thumbs.remove(&first_k);
                    }
                    self.thumbs.insert(path, image);
                }
                DecodeEvent::Saved {
                    dst_path,
                    format,
                    result,
                } => match result {
                    Ok(()) => self.set_toast(
                        format!("Saved '{}' ({}).", basename(&dst_path), format.name()),
                        false,
                    ),
                    Err(err) => self.set_toast(err, true),
                },
                DecodeEvent::Trashed {
                    source_path,
                    result,
                } => match result {
                    Ok(_) => {
                        let was_active = self.active_path.as_deref() == Some(source_path.as_str());
                        self.media_cache.retain(|m| m.path != source_path);
                        self.thumbs.remove(&source_path);
                        self.thumbs_in_flight.remove(&source_path);
                        self.folder_paths.retain(|p| p != &source_path);
                        self.set_toast(
                            format!("Moved '{}' to Trash.", basename(&source_path)),
                            false,
                        );
                        if was_active {
                            if self.folder_paths.is_empty() {
                                self.current_idx = None;
                                self.active_path = None;
                                self.active_media = None;
                                self.loading = false;
                                self.load_error = None;
                                self.vp_cache = None;
                            } else {
                                let next_idx = self
                                    .current_idx
                                    .unwrap_or(0)
                                    .min(self.folder_paths.len() - 1);
                                let next_path = self.folder_paths[next_idx].clone();
                                self.select_index(next_idx, &next_path);
                            }
                        } else {
                            self.current_idx = self
                                .active_path
                                .as_ref()
                                .and_then(|ap| self.folder_paths.iter().position(|p| p == ap));
                        }
                    }
                    Err(err) => self.set_toast(err, true),
                },
                DecodeEvent::WallpaperSet {
                    source_path,
                    result,
                } => match result {
                    Ok(_) => self.set_toast(
                        format!("Set '{}' as desktop wallpaper.", basename(&source_path)),
                        false,
                    ),
                    Err(err) => self.set_toast(err, true),
                },
            }
        }
    }

    fn insert_media_cache(&mut self, media: DecodedMedia) {
        self.media_cache.retain(|m| m.path != media.path);
        self.media_cache.push(media);
        while self.media_cache.len() > MAX_CACHED_IMAGES
            || self.cached_memory_bytes() > MAX_CACHED_BYTES
        {
            if self.media_cache.len() <= 1 {
                break;
            }
            self.media_cache.remove(0);
        }
    }

    fn cached_memory_bytes(&self) -> usize {
        self.media_cache
            .iter()
            .map(DecodedMedia::memory_bytes)
            .sum()
    }

    fn recompute_fit_zoom(&mut self) {
        if let Some(ref media) = self.active_media {
            let (dw, dh) = self.orient.dimensions(media.width(), media.height());
            self.zoom = compute_fit_zoom(dw, dh, self.last_canvas_rect.w, self.last_canvas_rect.h);
        }
    }

    fn clamp_current_pan(&mut self) {
        if let Some(ref media) = self.active_media {
            let (dw, dh) = self.orient.dimensions(media.width(), media.height());
            let (px, py) = clamp_pan(
                self.pan_x,
                self.pan_y,
                dw,
                dh,
                self.zoom,
                self.last_canvas_rect.w,
                self.last_canvas_rect.h,
            );
            self.pan_x = px;
            self.pan_y = py;
        }
    }

    fn set_toast(&mut self, msg: String, is_error: bool) {
        self.toast = Some((msg, is_error, 4000));
    }

    fn persist_config(&self) {
        let _ = self.config.save_to_path(&self.config_path);
    }

    // ---- Public inspection getters for tests ----

    /// True if the viewer is currently waiting on a background decode for the active image.
    pub fn is_loading(&self) -> bool {
        self.loading
    }

    /// True if background worker still has queued preload/thumbnail work.
    pub fn has_pending_work(&self) -> bool {
        self.loading || self.worker.has_pending()
    }

    /// Active image path, if any.
    pub fn active_path(&self) -> Option<&str> {
        self.active_path.as_deref()
    }

    /// Active decoded media, if any.
    pub fn active_media(&self) -> Option<&DecodedMedia> {
        self.active_media.as_ref()
    }

    /// Active plain-language load error, if any.
    pub fn load_error(&self) -> Option<&str> {
        self.load_error.as_deref()
    }

    /// Number of images discovered in the active folder.
    pub fn folder_len(&self) -> usize {
        self.folder_paths.len()
    }

    /// Returns the index of the active image within the current folder, if any.
    pub fn current_index(&self) -> Option<usize> {
        self.current_idx
    }

    /// Active zoom factor.
    pub fn zoom(&self) -> f32 {
        self.zoom
    }

    /// Active zoom mode.
    pub fn zoom_mode(&self) -> ZoomMode {
        self.zoom_mode
    }

    /// Active pan offset `(pan_x, pan_y)`.
    pub fn pan(&self) -> (f32, f32) {
        (self.pan_x, self.pan_y)
    }

    /// Active lossless orientation.
    pub fn orientation(&self) -> Orientation {
        self.orient
    }

    /// Current GIF animation frame index.
    pub fn anim_frame(&self) -> usize {
        self.anim_frame
    }

    /// True if fullscreen mode is active.
    pub fn is_fullscreen(&self) -> bool {
        self.fullscreen
    }

    /// True if slideshow mode is active.
    pub fn is_slideshow(&self) -> bool {
        self.slideshow_active
    }

    /// True if the info panel is visible.
    pub fn show_info(&self) -> bool {
        self.config.show_info
    }

    /// True if the thumbnail strip is visible.
    pub fn show_thumbnails(&self) -> bool {
        self.config.show_thumbnails
    }

    /// Number of cached preloaded full images.
    pub fn cached_image_count(&self) -> usize {
        self.media_cache.len()
    }

    /// Number of decoded thumbnails cached.
    pub fn cached_thumb_count(&self) -> usize {
        self.thumbs.values().filter(|v| v.is_some()).count()
    }

    // ---- Rendering helpers ----

    fn update_timers(&mut self, ui: &mut Ui<'_>) {
        let now_ms = ui.input().elapsed.as_millis() as u64;
        let dt_ms = self
            .last_frame_ms
            .map(|prev| now_ms.saturating_sub(prev))
            .unwrap_or(0);
        self.last_frame_ms = Some(now_ms);

        // Expire toast message.
        if let Some((_, _, ref mut rem)) = self.toast {
            if dt_ms >= *rem {
                self.toast = None;
            } else {
                *rem -= dt_ms;
                ui.request_repaint_after(Duration::from_millis((*rem).min(500)));
            }
        }

        // Advance animated GIF frames.
        if let Some(ref media) = self.active_media
            && media.frames.len() > 1
            && self.anim_playing
        {
            let delay = u64::from(media.frames[self.anim_frame].display_delay_ms().max(20));
            self.anim_elapsed_ms = self.anim_elapsed_ms.saturating_add(dt_ms);
            if self.anim_elapsed_ms >= delay {
                self.anim_elapsed_ms %= delay;
                self.anim_frame = (self.anim_frame + 1) % media.frames.len();
                self.vp_cache = None;
            }
            let next_wait = delay.saturating_sub(self.anim_elapsed_ms).max(16);
            ui.request_repaint_after(Duration::from_millis(next_wait));
        }

        // Advance slideshow timer (paused while any modal dialog is open).
        if self.slideshow_active && self.dialog == ActiveDialog::None && self.folder_paths.len() > 1
        {
            let interval = u64::from(self.config.slideshow_ms.max(1000));
            self.slideshow_elapsed_ms = self.slideshow_elapsed_ms.saturating_add(dt_ms);
            if self.slideshow_elapsed_ms >= interval {
                self.slideshow_elapsed_ms = 0;
                self.next_image();
            }
            let wait = interval.saturating_sub(self.slideshow_elapsed_ms).max(50);
            ui.request_repaint_after(Duration::from_millis(wait));
        }

        if self.loading {
            ui.request_repaint_after(Duration::from_millis(24));
        }
    }

    fn handle_shortcuts(&mut self, ui: &mut Ui<'_>) {
        let keys = ui.input().keys.clone();
        for kev in keys {
            if !matches!(kev.action, KeyAction::Pressed | KeyAction::Repeated) {
                continue;
            }
            let mods = kev.modifiers;

            // Modal dialog ESC / Enter handling first.
            if self.dialog != ActiveDialog::None {
                if kev.code == KEY_ESC {
                    self.dialog = ActiveDialog::None;
                }
                continue;
            }

            if mods.ctrl && !mods.alt {
                match kev.code {
                    KEY_O => self.open_file_dialog(),
                    KEY_S => self.open_save_as_dialog(),
                    KEY_0 => self.set_fit(),
                    KEY_1 => self.set_actual_size(),
                    KEY_EQUAL => {
                        let c = self.last_canvas_rect.center();
                        self.zoom_by_at(1.25, c.x, c.y);
                    }
                    KEY_MINUS => {
                        let c = self.last_canvas_rect.center();
                        self.zoom_by_at(0.8, c.x, c.y);
                    }
                    KEY_Q => ui.close_window(),
                    _ => {}
                }
            } else if !mods.ctrl && !mods.alt {
                match kev.code {
                    KEY_LEFT | KEY_PAGEUP => self.prev_image(),
                    KEY_RIGHT | KEY_PAGEDOWN => self.next_image(),
                    KEY_HOME if !self.folder_paths.is_empty() => {
                        let p = self.folder_paths[0].clone();
                        self.select_index(0, &p);
                    }
                    KEY_END if !self.folder_paths.is_empty() => {
                        let last = self.folder_paths.len() - 1;
                        let p = self.folder_paths[last].clone();
                        self.select_index(last, &p);
                    }
                    KEY_EQUAL => {
                        let c = self.last_canvas_rect.center();
                        self.zoom_by_at(1.25, c.x, c.y);
                    }
                    KEY_MINUS => {
                        let c = self.last_canvas_rect.center();
                        self.zoom_by_at(0.8, c.x, c.y);
                    }
                    KEY_F | KEY_0 => self.set_fit(),
                    KEY_1 => self.set_actual_size(),
                    KEY_R => {
                        if mods.shift {
                            self.rotate_ccw();
                        } else {
                            self.rotate_cw();
                        }
                    }
                    KEY_H => self.flip_horizontal(),
                    KEY_V => self.flip_vertical(),
                    KEY_I => self.toggle_info(),
                    KEY_T => self.toggle_thumbnails(),
                    KEY_S => self.toggle_slideshow(),
                    KEY_SPACE => {
                        if self
                            .active_media
                            .as_ref()
                            .is_some_and(|m| m.frames.len() > 1)
                        {
                            self.anim_playing = !self.anim_playing;
                        } else {
                            self.toggle_slideshow();
                        }
                    }
                    KEY_F11 => self.toggle_fullscreen(),
                    KEY_ESC if self.fullscreen => self.toggle_fullscreen(),
                    KEY_DELETE => {
                        if let Some(p) = self.active_path.clone() {
                            self.dialog = ActiveDialog::ConfirmTrash { path: p };
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    fn open_file_dialog(&mut self) {
        let dir = self
            .active_path
            .as_deref()
            .map(parent_dir)
            .filter(|d| !d.is_empty())
            .map(String::from)
            .unwrap_or_else(|| self.home_dir.clone());
        self.open_path_input = dir;
        self.dialog = ActiveDialog::OpenFile;
    }

    fn draw_toolbar(&mut self, ui: &mut Ui<'_>, rect: RectF) {
        let colors = *ui.colors();
        let fonts = *ui.fonts();
        ui.painter().fill_rect(rect, colors.surface2);
        ui.painter()
            .hline(rect.x, rect.bottom() - 1.0, rect.w, colors.line);

        let has_img = self.active_media.is_some();
        let has_many = self.folder_paths.len() > 1;
        let btn_h = 28.0;
        let by = rect.y + (rect.h - btn_h) * 0.5;
        let mut x = rect.x + 8.0;

        if self.tool_btn(
            ui,
            "vw_open",
            "Open",
            RectF::new(x, by, 54.0, btn_h),
            false,
            true,
        ) {
            self.open_file_dialog();
        }
        x += 60.0;

        if self.tool_btn(
            ui,
            "vw_prev",
            "Prev",
            RectF::new(x, by, 48.0, btn_h),
            false,
            has_many,
        ) {
            self.prev_image();
        }
        x += 52.0;

        if self.tool_btn(
            ui,
            "vw_next",
            "Next",
            RectF::new(x, by, 48.0, btn_h),
            false,
            has_many,
        ) {
            self.next_image();
        }
        x += 58.0;

        ui.painter()
            .vline(x, rect.y + 8.0, rect.h - 16.0, colors.line);
        x += 8.0;

        if self.tool_btn(
            ui,
            "vw_zout",
            "-",
            RectF::new(x, by, 28.0, btn_h),
            false,
            has_img,
        ) {
            let c = self.last_canvas_rect.center();
            self.zoom_by_at(0.8, c.x, c.y);
        }
        x += 32.0;

        let pct = format!("{}%", (self.zoom * 100.0 + 0.5) as u32);
        let mut st = fonts.body;
        st.color = colors.text.premultiplied();
        let pw = ui.measure_text(&pct, st).w;
        ui.painter().text(
            Point::new(x + (44.0 - pw).max(0.0) * 0.5, by + 6.0),
            pct,
            st,
        );
        x += 46.0;

        if self.tool_btn(
            ui,
            "vw_zin",
            "+",
            RectF::new(x, by, 28.0, btn_h),
            false,
            has_img,
        ) {
            let c = self.last_canvas_rect.center();
            self.zoom_by_at(1.25, c.x, c.y);
        }
        x += 34.0;

        if self.tool_btn(
            ui,
            "vw_fit",
            "Fit",
            RectF::new(x, by, 38.0, btn_h),
            has_img && self.zoom_mode == ZoomMode::Fit,
            has_img,
        ) {
            self.set_fit();
        }
        x += 42.0;

        if self.tool_btn(
            ui,
            "vw_100",
            "1:1",
            RectF::new(x, by, 38.0, btn_h),
            self.zoom_mode == ZoomMode::ActualSize,
            has_img,
        ) {
            self.set_actual_size();
        }
        x += 48.0;

        ui.painter()
            .vline(x, rect.y + 8.0, rect.h - 16.0, colors.line);
        x += 8.0;

        if self.tool_btn(
            ui,
            "vw_rotl",
            "Rot L",
            RectF::new(x, by, 48.0, btn_h),
            false,
            has_img,
        ) {
            self.rotate_ccw();
        }
        x += 52.0;

        if self.tool_btn(
            ui,
            "vw_rotr",
            "Rot R",
            RectF::new(x, by, 48.0, btn_h),
            false,
            has_img,
        ) {
            self.rotate_cw();
        }
        x += 52.0;

        if self.tool_btn(
            ui,
            "vw_fliph",
            "Flip H",
            RectF::new(x, by, 50.0, btn_h),
            self.orient.flip_h,
            has_img,
        ) {
            self.flip_horizontal();
        }
        x += 54.0;

        if self.tool_btn(
            ui,
            "vw_flipv",
            "Flip V",
            RectF::new(x, by, 50.0, btn_h),
            self.orient.flip_v,
            has_img,
        ) {
            self.flip_vertical();
        }

        // Right-aligned actions (drawn right to left so narrow 1024px windows stay clean).
        let mut rx = rect.right() - 8.0;

        rx -= 54.0;
        if self.tool_btn(
            ui,
            "vw_trash",
            "Trash",
            RectF::new(rx, by, 54.0, btn_h),
            false,
            self.active_path.is_some(),
        ) && let Some(p) = self.active_path.clone()
        {
            self.dialog = ActiveDialog::ConfirmTrash { path: p };
        }
        rx -= 6.0;

        rx -= 66.0;
        if self.tool_btn(
            ui,
            "vw_saveas",
            "Save As",
            RectF::new(rx, by, 66.0, btn_h),
            false,
            has_img,
        ) {
            self.open_save_as_dialog();
        }
        rx -= 6.0;

        rx -= 76.0;
        if self.tool_btn(
            ui,
            "vw_wall",
            "Wallpaper",
            RectF::new(rx, by, 76.0, btn_h),
            false,
            has_img,
        ) {
            let _ = self.apply_as_wallpaper();
        }
        rx -= 6.0;

        rx -= 44.0;
        if self.tool_btn(
            ui,
            "vw_info",
            "Info",
            RectF::new(rx, by, 44.0, btn_h),
            self.config.show_info,
            true,
        ) {
            self.toggle_info();
        }
        rx -= 6.0;

        rx -= 58.0;
        if self.tool_btn(
            ui,
            "vw_slide",
            if self.slideshow_active {
                "Stop"
            } else {
                "Slide"
            },
            RectF::new(rx, by, 58.0, btn_h),
            self.slideshow_active,
            has_many,
        ) {
            self.toggle_slideshow();
        }
        rx -= 6.0;

        rx -= 44.0;
        if self.tool_btn(
            ui,
            "vw_fs",
            "Full",
            RectF::new(rx, by, 44.0, btn_h),
            self.fullscreen,
            true,
        ) {
            self.toggle_fullscreen();
        }
    }

    fn tool_btn(
        &self,
        ui: &mut Ui<'_>,
        id_str: &str,
        label: &str,
        rect: RectF,
        active: bool,
        enabled: bool,
    ) -> bool {
        let colors = *ui.colors();
        let fonts = *ui.fonts();
        let id = ui.make_id(id_str);
        let resp = if enabled && self.dialog == ActiveDialog::None {
            ui.interact(id, rect, true)
        } else {
            fe_ui::Response::default()
        };
        ui.record_widget(id, "button", label, rect);

        let bg = if active {
            colors.accent_soft
        } else if resp.pressed {
            colors.surface3
        } else if resp.hovered {
            colors.surface
        } else {
            colors.surface2
        };
        let border = if active {
            colors.accent
        } else if resp.hovered {
            colors.line_strong
        } else {
            colors.line
        };
        ui.painter().fill_round_rect(rect, 5.0, bg);
        ui.painter().stroke_round_rect(rect, 5.0, 1.0, border);

        let mut st = fonts.caption;
        st.color = if !enabled {
            colors.text3.premultiplied()
        } else if active {
            colors.accent.premultiplied()
        } else {
            colors.text.premultiplied()
        };
        let m = ui.measure_text(label, st);
        ui.painter().text(
            Point::new(
                rect.x + (rect.w - m.w).max(0.0) * 0.5,
                rect.y + (rect.h - m.h).max(0.0) * 0.5,
            ),
            label,
            st,
        );
        resp.clicked
    }

    fn draw_canvas(&mut self, ui: &mut Ui<'_>, rect: RectF) {
        let colors = *ui.colors();
        let fonts = *ui.fonts();
        let size_changed = (self.last_canvas_rect.w - rect.w).abs() > 0.5
            || (self.last_canvas_rect.h - rect.h).abs() > 0.5;
        self.last_canvas_rect = rect;
        if size_changed && self.zoom_mode == ZoomMode::Fit {
            self.recompute_fit_zoom();
            self.vp_cache = None;
        }

        let canvas_bg = if ui.theme().id.is_dark() {
            Color::rgb(18, 20, 24)
        } else {
            colors.surface
        };
        ui.painter().fill_rect(rect, canvas_bg);

        let cid = ui.make_id("viewer_canvas");
        let resp = ui.interact(cid, rect, true);
        ui.record_widget(cid, "canvas", "Image Viewport", rect);

        // Pointer zoom, pan drag, and double-click fit/1:1 toggle.
        if self.dialog == ActiveDialog::None && self.active_media.is_some() {
            let ptr = ui.input().pointer;
            if resp.hovered {
                if self.pan_dragging {
                    ui.set_pointer(PointerShape::Grabbing);
                } else if self.zoom_mode != ZoomMode::Fit {
                    ui.set_pointer(PointerShape::Grab);
                }
                let scroll_y = ptr.scroll_delta.y;
                if scroll_y.abs() > 0.01 {
                    let factor = if scroll_y > 0.0 { 1.15 } else { 1.0 / 1.15 };
                    let pos = ptr.pos.unwrap_or_else(|| rect.center());
                    self.zoom_by_at(factor, pos.x, pos.y);
                }
            }
            if resp.double_clicked {
                if self.zoom_mode == ZoomMode::Fit {
                    self.set_actual_size();
                } else {
                    self.set_fit();
                }
            } else if resp.pressed && ptr.primary_pressed() {
                self.pan_dragging = true;
                self.pan_last_pos = ptr.pos;
            }
            if self.pan_dragging {
                if ptr.primary_down
                    && let Some(pos) = ptr.pos
                {
                    if let Some(prev) = self.pan_last_pos {
                        let dx = pos.x - prev.x;
                        let dy = pos.y - prev.y;
                        if dx.abs() > 0.01 || dy.abs() > 0.01 {
                            self.pan_x += dx;
                            self.pan_y += dy;
                            self.clamp_current_pan();
                            self.vp_cache = None;
                        }
                    }
                    self.pan_last_pos = Some(pos);
                } else {
                    self.pan_dragging = false;
                    self.pan_last_pos = None;
                }
            }
        }

        // Loading / error / empty states.
        if self.loading {
            ui.with_rect(
                RectF::new(rect.x + 24.0, rect.y + rect.h * 0.35, rect.w - 48.0, 140.0),
                StackLayout::column(8.0),
                |ui| {
                    ui.empty_state(
                        "image",
                        "Opening image...",
                        "Decoding picture in a background thread.",
                    );
                },
            );
            return;
        }

        if let Some(err) = self.load_error.clone() {
            let card = RectF::new(
                rect.x + (rect.w - 460.0).max(20.0) * 0.5,
                rect.y + (rect.h - 170.0).max(20.0) * 0.5,
                460.0f32.min(rect.w - 40.0),
                170.0,
            );
            ui.painter().fill_round_rect(card, 10.0, colors.surface);
            ui.painter()
                .stroke_round_rect(card, 10.0, 1.0, colors.danger);
            let mut title_st = fonts.dialog_title;
            title_st.color = colors.danger.premultiplied();
            ui.painter().text(
                Point::new(card.x + 20.0, card.y + 20.0),
                "Could not open image",
                title_st,
            );

            let mut body_st = fonts.body;
            body_st.color = colors.text.premultiplied();
            let lines = wrap_words(&err, 54);
            for (i, ln) in lines.iter().take(4).enumerate() {
                ui.painter().text(
                    Point::new(card.x + 20.0, card.y + 54.0 + i as f32 * 20.0),
                    ln.as_str(),
                    body_st,
                );
            }
            if let Some(ref p) = self.active_path {
                let mut cap = fonts.caption;
                cap.color = colors.text3.premultiplied();
                ui.painter().text(
                    Point::new(card.x + 20.0, card.bottom() - 28.0),
                    basename(p),
                    cap,
                );
            }
            return;
        }

        let Some(ref media) = self.active_media else {
            ui.with_rect(
                RectF::new(rect.x + 24.0, rect.y + rect.h * 0.30, rect.w - 48.0, 160.0),
                StackLayout::column(8.0),
                |ui| {
                    ui.empty_state(
                        "image",
                        "No image open",
                        "Click Open or press Ctrl+O to view PNG, JPEG, GIF, BMP, QOI, or PPM pictures.",
                    );
                },
            );
            return;
        };

        // Composite or reuse cached viewport tile.
        let vp_w = (rect.w as u32).clamp(1, 4096);
        let vp_h = (rect.h as u32).clamp(1, 4096);
        let dark = ui.theme().id.is_dark();
        let frame_idx = self.anim_frame.min(media.frames.len() - 1);
        let key = ViewportCacheKey {
            path: media.path.clone(),
            frame_idx,
            orient: self.orient,
            zoom_bits: self.zoom.to_bits(),
            pan_x_bits: self.pan_x.to_bits(),
            pan_y_bits: self.pan_y.to_bits(),
            vp_w,
            vp_h,
            dark_mode: dark,
        };
        let needs_rebuild = self.vp_cache.as_ref().is_none_or(|c| c.key != key);
        if needs_rebuild {
            let (ca, cb) = if dark {
                (0xFF28_2C34, 0xFF34_3944)
            } else {
                (0xFFE4_E7EC, 0xFFF4_F6F8)
            };
            let tile = render_viewport_tile(
                &media.frames[frame_idx].image,
                self.orient,
                self.zoom,
                self.pan_x,
                self.pan_y,
                vp_w,
                vp_h,
                ca,
                cb,
                canvas_bg.premultiplied(),
            );
            self.vp_cache = Some(ViewportCache { key, tile });
        }
        if let Some(ref cache) = self.vp_cache {
            ui.painter().image(rect, &cache.tile);
        }

        // Truncated image warning banner at top of viewport.
        if media.truncated {
            let banner = RectF::new(
                rect.x + 12.0,
                rect.y + 10.0,
                (rect.w - 24.0).min(520.0),
                30.0,
            );
            ui.painter().fill_round_rect(banner, 6.0, colors.surface2);
            ui.painter()
                .stroke_round_rect(banner, 6.0, 1.0, colors.copper);
            let mut st = fonts.caption;
            st.color = colors.copper.premultiplied();
            ui.painter().text(
                Point::new(banner.x + 10.0, banner.y + 8.0),
                "File appears incomplete: displaying partial decoded image.",
                st,
            );
        }

        // Fullscreen hint badge when chrome is hidden.
        if self.fullscreen {
            let pill = RectF::new(rect.right() - 210.0, rect.y + 10.0, 198.0, 26.0);
            ui.painter()
                .fill_round_rect(pill, 13.0, colors.surface2.with_alpha(210));
            let mut st = fonts.caption;
            st.color = colors.text2.premultiplied();
            ui.painter().text(
                Point::new(pill.x + 12.0, pill.y + 6.0),
                "Fullscreen: Esc or F11 to exit",
                st,
            );
        }
    }

    fn draw_info_panel(&self, ui: &mut Ui<'_>, rect: RectF) {
        let colors = *ui.colors();
        let fonts = *ui.fonts();
        ui.painter().fill_rect(rect, colors.surface2);
        ui.painter().vline(rect.x, rect.y, rect.h, colors.line);

        let mut h_st = fonts.dialog_title;
        h_st.color = colors.text.premultiplied();
        ui.painter()
            .text(Point::new(rect.x + 14.0, rect.y + 14.0), "Image Info", h_st);
        ui.painter()
            .hline(rect.x + 12.0, rect.y + 42.0, rect.w - 24.0, colors.line);

        let mut y = rect.y + 54.0;
        let rows: Vec<(&str, String)> = if let Some(ref m) = self.active_media {
            let (dw, dh) = self.orient.dimensions(m.width(), m.height());
            let mut r = alloc::vec![
                ("Name", String::from(basename(&m.path))),
                ("Format", String::from(m.format.name())),
                ("Dimensions", format!("{} x {} px", m.width(), m.height())),
                ("Displayed", format!("{dw} x {dh} px")),
                ("Transform", self.orient.describe()),
                ("File size", format_bytes(m.file_bytes)),
                (
                    "Alpha",
                    String::from(if m.opaque { "Opaque" } else { "Transparent" }),
                ),
                (
                    "Frames",
                    if m.frames.len() > 1 {
                        format!("{} (animated)", m.frames.len())
                    } else {
                        String::from("1 (still)")
                    },
                ),
                ("Zoom", format!("{}%", (self.zoom * 100.0 + 0.5) as u32)),
            ];
            if m.truncated {
                r.push(("Integrity", String::from("Truncated / partial")));
            }
            r.push(("Folder", String::from(parent_dir(&m.path))));
            r
        } else {
            alloc::vec![("Status", String::from("No image loaded"))]
        };

        let mut lbl_st = fonts.caption;
        lbl_st.color = colors.text3.premultiplied();
        let mut val_st = fonts.body;
        val_st.color = colors.text.premultiplied();

        for (label, val) in rows {
            if y + 36.0 > rect.bottom() {
                break;
            }
            ui.painter()
                .text(Point::new(rect.x + 14.0, y), label, lbl_st);
            let clipped = truncate_chars(&val, 28);
            ui.painter()
                .text(Point::new(rect.x + 14.0, y + 15.0), clipped, val_st);
            y += 42.0;
        }
    }

    fn draw_thumbnail_strip(&mut self, ui: &mut Ui<'_>, rect: RectF) {
        let colors = *ui.colors();
        let fonts = *ui.fonts();
        ui.painter().fill_rect(rect, colors.surface2);
        ui.painter().hline(rect.x, rect.y, rect.w, colors.line);

        if self.folder_paths.is_empty() {
            return;
        }

        let item_w = THUMB_W as f32 + 12.0;
        let item_h = THUMB_H as f32 + 10.0;
        let gap = 8.0;
        let total_w = self.folder_paths.len() as f32 * (item_w + gap) + 16.0;
        let max_scroll = (total_w - rect.w).max(0.0);

        let strip_id = ui.make_id("viewer_thumb_strip");
        let strip_resp = ui.interact(strip_id, rect, false);
        if strip_resp.hovered && self.dialog == ActiveDialog::None {
            let delta = ui.input().pointer.scroll_delta;
            let shift = if delta.x.abs() > 0.01 {
                delta.x
            } else {
                delta.y
            };
            if shift.abs() > 0.01 {
                self.thumb_scroll_x = (self.thumb_scroll_x + shift * 2.0).clamp(0.0, max_scroll);
            }
        }
        self.thumb_scroll_x = self.thumb_scroll_x.clamp(0.0, max_scroll);

        let mut clicked_idx: Option<usize> = None;
        ui.with_clip_rect(rect, |ui| {
            let mut x = rect.x + 8.0 - self.thumb_scroll_x;
            let y = rect.y + (rect.h - item_h) * 0.5;
            for (idx, p) in self.folder_paths.iter().enumerate() {
                let item_rect = RectF::new(x, y, item_w, item_h);
                x += item_w + gap;
                if item_rect.right() < rect.x - 20.0 || item_rect.x > rect.right() + 20.0 {
                    continue;
                }
                let active = self.current_idx == Some(idx);
                let tid = ui.make_id(("vw_thumb", idx));
                let resp = if self.dialog == ActiveDialog::None {
                    ui.interact(tid, item_rect, true)
                } else {
                    fe_ui::Response::default()
                };
                if resp.clicked {
                    clicked_idx = Some(idx);
                }

                let bg = if active {
                    colors.accent_soft
                } else {
                    colors.surface
                };
                let border = if active {
                    colors.accent
                } else if resp.hovered {
                    colors.line_strong
                } else {
                    colors.line
                };
                ui.painter().fill_round_rect(item_rect, 6.0, bg);
                ui.painter().stroke_round_rect(
                    item_rect,
                    6.0,
                    if active { 2.0 } else { 1.0 },
                    border,
                );

                if let Some(Some(img)) = self.thumbs.get(p) {
                    let iw = img.width as f32;
                    let ih = img.height as f32;
                    let ix = item_rect.x + (item_rect.w - iw) * 0.5;
                    let iy = item_rect.y + (item_rect.h - ih) * 0.5;
                    ui.painter().image(RectF::new(ix, iy, iw, ih), img);
                } else {
                    let mut cap = fonts.caption;
                    cap.color = colors.text3.premultiplied();
                    let short = truncate_chars(basename(p), 10);
                    ui.painter().text(
                        Point::new(item_rect.x + 6.0, item_rect.y + 24.0),
                        short,
                        cap,
                    );
                }
            }
        });

        if let Some(idx) = clicked_idx {
            let p = self.folder_paths[idx].clone();
            self.select_index(idx, &p);
        }
    }

    fn draw_status_bar(&self, ui: &mut Ui<'_>, rect: RectF) {
        let colors = *ui.colors();
        let fonts = *ui.fonts();
        ui.painter().fill_rect(rect, colors.surface2);
        ui.painter().hline(rect.x, rect.y, rect.w, colors.line);

        let mut st = fonts.caption;
        st.color = colors.text2.premultiplied();

        let left = if let Some((ref msg, is_err, _)) = self.toast {
            if is_err {
                st.color = colors.danger.premultiplied();
            } else {
                st.color = colors.accent.premultiplied();
            }
            msg.clone()
        } else if let Some(ref media) = self.active_media {
            let idx_str = self
                .current_idx
                .map(|i| format!("{}/{}", i + 1, self.folder_paths.len()))
                .unwrap_or_else(|| String::from("1/1"));
            let anim_str = if media.frames.len() > 1 {
                format!(
                    " | Frame {}/{}{}",
                    self.anim_frame + 1,
                    media.frames.len(),
                    if self.anim_playing { "" } else { " (paused)" }
                )
            } else {
                String::new()
            };
            format!(
                "{} | {} | {} x {} px | {} ({}){}",
                basename(&media.path),
                media.format.name(),
                media.width(),
                media.height(),
                format_bytes(media.file_bytes),
                idx_str,
                anim_str
            )
        } else {
            String::from("Ready")
        };

        ui.painter()
            .text(Point::new(rect.x + 12.0, rect.y + 7.0), left, st);

        let right = format!(
            "{} | {}%{}",
            self.orient.describe(),
            (self.zoom * 100.0 + 0.5) as u32,
            if self.slideshow_active {
                " | Slideshow"
            } else {
                ""
            }
        );
        let mut rst = fonts.caption;
        rst.color = colors.text3.premultiplied();
        let rw = ui.measure_text(&right, rst).w;
        ui.painter().text(
            Point::new((rect.right() - rw - 12.0).max(rect.x + 260.0), rect.y + 7.0),
            right,
            rst,
        );
    }

    fn draw_dialogs(&mut self, ui: &mut Ui<'_>) {
        match self.dialog.clone() {
            ActiveDialog::None => {}
            ActiveDialog::OpenFile => {
                match ui.file_chooser(FileChooserMode::OpenFile, &mut self.open_path_input) {
                    FileChooserResult::Selected(p) => {
                        self.dialog = ActiveDialog::None;
                        self.open_path(&p);
                    }
                    FileChooserResult::Cancelled => {
                        self.dialog = ActiveDialog::None;
                    }
                    FileChooserResult::Pending => {}
                }
            }
            ActiveDialog::SaveAs {
                mut path_input,
                mut format,
                jpeg_quality,
            } => {
                let mut confirm = false;
                let mut cancel = false;
                let enter_pressed = ui
                    .input()
                    .keys
                    .iter()
                    .any(|k| k.action == KeyAction::Pressed && k.code == KEY_ENTER);
                let spec = DialogSpec {
                    id: ui.make_id("vw_saveas_dlg"),
                    title: String::from("Save Image As"),
                    size: Size::new(500.0, 260.0),
                    modal: true,
                    native_window: false,
                };
                ui.dialog(spec, |ui| {
                    ui.label("Destination path:");
                    ui.text_field_with(
                        "vw_saveas_path",
                        &mut path_input,
                        &TextFieldOptions {
                            placeholder: "/path/to/output.png",
                            ..TextFieldOptions::default()
                        },
                    );
                    ui.label("Output format:");
                    let fmts = [Format::Png, Format::Jpeg, Format::Bmp, Format::Qoi];
                    ui.row_with(StackLayout::row(8.0), |ui| {
                        for f in fmts {
                            let style = if format == f {
                                ButtonStyle::Primary
                            } else {
                                ButtonStyle::Normal
                            };
                            if ui.button_styled(f.name(), style).clicked {
                                format = f;
                                path_input = replace_extension(&path_input, f.extension());
                            }
                        }
                    });
                    ui.row_with(StackLayout::row(8.0), |ui| {
                        if ui.button_styled("Save", ButtonStyle::Primary).clicked || enter_pressed {
                            confirm = true;
                        }
                        if ui.button_styled("Cancel", ButtonStyle::Normal).clicked {
                            cancel = true;
                        }
                    });
                });
                if confirm {
                    let trimmed = path_input.trim();
                    if trimmed.is_empty() {
                        self.set_toast(String::from("Please enter a destination file path."), true);
                        self.dialog = ActiveDialog::SaveAs {
                            path_input,
                            format,
                            jpeg_quality,
                        };
                    } else {
                        let effective_fmt = Format::from_file_name(trimmed)
                            .filter(|f| f.can_encode())
                            .unwrap_or(format);
                        self.dialog = ActiveDialog::None;
                        let _ =
                            self.save_active_as_with_quality(trimmed, effective_fmt, jpeg_quality);
                    }
                } else if cancel {
                    self.dialog = ActiveDialog::None;
                } else {
                    self.dialog = ActiveDialog::SaveAs {
                        path_input,
                        format,
                        jpeg_quality,
                    };
                }
            }
            ActiveDialog::ConfirmTrash { path } => {
                let mut confirm = false;
                let mut cancel = false;
                let spec = DialogSpec {
                    id: ui.make_id("vw_trash_dlg"),
                    title: String::from("Move to Trash"),
                    size: Size::new(420.0, 170.0),
                    modal: true,
                    native_window: false,
                };
                ui.dialog(spec, |ui| {
                    ui.label(&format!("Move '{}' to the Trash?", basename(&path)));
                    ui.row_with(StackLayout::row(8.0), |ui| {
                        if ui
                            .button_styled("Move to Trash", ButtonStyle::Danger)
                            .clicked
                        {
                            confirm = true;
                        }
                        if ui.button_styled("Cancel", ButtonStyle::Normal).clicked {
                            cancel = true;
                        }
                    });
                });
                if confirm {
                    self.dialog = ActiveDialog::None;
                    self.trash_path(path);
                } else if cancel {
                    self.dialog = ActiveDialog::None;
                }
            }
        }
    }
}

impl App for ViewerApp {
    fn update(&mut self, ui: &mut Ui<'_>) {
        self.poll_worker();
        self.update_timers(ui);

        let size = ui.window_size();
        let cur_win = (size.w as u32, size.h as u32);
        if cur_win != self.last_win_size && cur_win.0 >= 640 && cur_win.1 >= 420 && !self.fullscreen
        {
            self.last_win_size = cur_win;
            self.config.window_width = cur_win.0;
            self.config.window_height = cur_win.1;
            self.config_dirty_ms = Some(400);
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

        self.handle_shortcuts(ui);

        if let Some(ref p) = self.active_path {
            ui.set_title(format!("{} - Image Viewer", basename(p)));
        } else {
            ui.set_title("Image Viewer");
        }

        let w = size.w;
        let h = size.h;

        if self.fullscreen {
            self.draw_canvas(ui, RectF::new(0.0, 0.0, w, h));
        } else {
            let toolbar_rect = RectF::new(0.0, 0.0, w, TOOLBAR_H);
            let status_rect = RectF::new(0.0, (h - STATUS_H).max(TOOLBAR_H), w, STATUS_H);
            let show_thumbs = self.config.show_thumbnails && !self.folder_paths.is_empty();
            let thumb_h = if show_thumbs { THUMB_BAR_H } else { 0.0 };
            let thumb_rect = RectF::new(0.0, (status_rect.y - thumb_h).max(TOOLBAR_H), w, thumb_h);
            let body_h = (thumb_rect.y - TOOLBAR_H).max(60.0);
            let info_w = if self.config.show_info {
                INFO_PANEL_W
            } else {
                0.0
            };
            let canvas_rect = RectF::new(0.0, TOOLBAR_H, (w - info_w).max(160.0), body_h);
            let info_rect = RectF::new(canvas_rect.right(), TOOLBAR_H, info_w, body_h);

            self.draw_toolbar(ui, toolbar_rect);
            self.draw_canvas(ui, canvas_rect);
            if self.config.show_info {
                self.draw_info_panel(ui, info_rect);
            }
            if show_thumbs {
                self.draw_thumbnail_strip(ui, thumb_rect);
            }
            self.draw_status_bar(ui, status_rect);
        }

        self.draw_dialogs(ui);

        if let Some(req) = self.fullscreen_cmd_pending.take() {
            ui.send_command(WindowCommand::SetState(req));
        }
    }
}

fn replace_extension(path_str: &str, new_ext: &str) -> String {
    let dir = parent_dir(path_str);
    let base = basename(path_str);
    let stem = base.rsplit_once('.').map(|(s, _)| s).unwrap_or(base);
    let file = format!("{stem}.{new_ext}");
    if dir.is_empty() {
        file
    } else {
        path::join(dir, &file)
    }
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for (i, ch) in s.chars().enumerate() {
        if i + 1 >= max_chars && s.chars().count() > max_chars {
            out.push_str("...");
            break;
        }
        out.push(ch);
    }
    out
}

fn wrap_words(text: &str, max_cols: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let mut cur = String::new();
    for word in text.split_whitespace() {
        if cur.is_empty() {
            cur.push_str(word);
        } else if cur.len() + 1 + word.len() <= max_cols {
            cur.push(' ');
            cur.push_str(word);
        } else {
            lines.push(cur);
            cur = String::from(word);
        }
    }
    if !cur.is_empty() {
        lines.push(cur);
    }
    lines
}

impl Drop for ViewerApp {
    fn drop(&mut self) {
        if self.config_dirty_ms.take().is_some() {
            self.persist_config();
        }
    }
}
