//! Main graphical file manager application built on `fe-ui`.

use alloc::boxed::Box;
use alloc::collections::BTreeSet;
use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::time::Duration;

use fe_abi::input::{
    KEY_A, KEY_BACKSPACE, KEY_C, KEY_D, KEY_DELETE, KEY_DOWN, KEY_END, KEY_ENTER, KEY_ESC, KEY_F,
    KEY_F2, KEY_F5, KEY_H, KEY_HOME, KEY_KPENTER, KEY_L, KEY_LEFT, KEY_N, KEY_PAGEDOWN, KEY_PAGEUP,
    KEY_R, KEY_RIGHT, KEY_UP, KEY_V, KEY_X,
};
use fe_font::{Align, Ellipsis, LayoutOptions, Wrap};
use fe_gfx::{Color, Point, RectF};
use fe_ui::{
    App, DialogSpec, Id, KeyAction, LabelStyle, MenuItem, Modifiers, PointerButton, PointerShape,
    Proxy, Size, SortOrder, StackLayout, TableColumn, TextFieldOptions, Ui, UiEvent,
};
use fe_ulib::process::{Child, Command, Stdio};
use fe_ulib::time::Instant;
use fe_ulib::{fs, path};

use crate::config::{DEFAULT_SIDEBAR_WIDTH, FilesConfig, SortColumn, ViewMode};
use crate::model::{self, FileEntry, Place, PlaceKind, SearchWorker};
use crate::ops::{self, ConflictChoice, OpManager, OpProgress};
use crate::thumbs::ThumbCache;

/// Top toolbar height in logical pixels.
const TOOLBAR_HEIGHT: f32 = 44.0;
/// Bottom status bar height in logical pixels.
const STATUSBAR_HEIGHT: f32 = 26.0;
/// Active operation / error banner height in logical pixels.
const BANNER_HEIGHT: f32 = 34.0;
/// List view table header height in logical pixels.
const TABLE_HEADER_HEIGHT: f32 = 30.0;
/// List view row height in logical pixels.
const LIST_ROW_HEIGHT: f32 = 30.0;
/// Icon grid card width in logical pixels.
const ICON_CELL_W: f32 = 112.0;
/// Icon grid card height in logical pixels.
const ICON_CELL_H: f32 = 104.0;
/// Icon grid inter-card gap in logical pixels.
const ICON_GRID_GAP: f32 = 8.0;
/// Icon grid row stride in logical pixels.
const ICON_ROW_HEIGHT: f32 = ICON_CELL_H + ICON_GRID_GAP;
/// Thumbnail decode box edge in pixels.
const THUMB_BOX_EDGE: u32 = 64;
/// Minimum pointer movement before activating drag or rubber-band selection.
const DRAG_THRESHOLD: f32 = 6.0;
/// Interval between automatic modification-time directory refresh checks.
const LIVE_REFRESH_INTERVAL: Duration = Duration::from_millis(750);
/// Interval between sidebar disk free-space refreshes.
const DISK_REFRESH_INTERVAL: Duration = Duration::from_secs(5);

/// Abstraction for launching files with the system handler (`open`).
pub trait FileOpener: Send + 'static {
    /// Opens `target_path` with the default handler program.
    fn open(&mut self, target_path: &str) -> Result<(), String>;
}

/// Default [`FileOpener`] invoking the Ferrite `open` program without blocking the UI.
pub struct SystemFileOpener {
    children: Vec<Child>,
}

impl SystemFileOpener {
    /// Creates a new system opener tracking spawned child handles so they are reaped.
    pub fn new() -> SystemFileOpener {
        SystemFileOpener {
            children: Vec::new(),
        }
    }

    fn reap_finished(&mut self) {
        self.children
            .retain_mut(|ch| matches!(ch.try_wait(), Ok(None)));
    }
}

impl Default for SystemFileOpener {
    fn default() -> SystemFileOpener {
        SystemFileOpener::new()
    }
}

impl FileOpener for SystemFileOpener {
    fn open(&mut self, target_path: &str) -> Result<(), String> {
        self.reap_finished();
        for program in ["open", "/bin/open"] {
            if let Ok(child) = Command::new(program)
                .arg(target_path)
                .stdin(Stdio::Null)
                .stdout(Stdio::Null)
                .stderr(Stdio::Null)
                .spawn()
            {
                self.children.push(child);
                return Ok(());
            }
        }
        Err(format!(
            "Could not launch the open handler for \"{target_path}\"."
        ))
    }
}

impl Drop for SystemFileOpener {
    fn drop(&mut self) {
        self.reap_finished();
    }
}

/// Construction options for [`FilesApp`].
pub struct FilesAppOptions {
    /// Initial directory to open (falls back to `home_dir` if `None`).
    pub initial_dir: Option<String>,
    /// Override home directory (defaults to `$HOME` or `/`).
    pub home_dir: Option<String>,
    /// Override Trash directory (defaults to `<home>/.local/share/Trash`).
    pub trash_root: Option<String>,
    /// Loaded persistent configuration.
    pub config: FilesConfig,
    /// Optional path where configuration changes are atomically persisted.
    pub config_path: Option<String>,
    /// Optional UI wake proxy for background workers.
    pub proxy: Option<Proxy>,
    /// File launch handler (`open`).
    pub opener: Box<dyn FileOpener>,
}

impl FilesAppOptions {
    /// Builds default runtime options using the current environment.
    pub fn from_env(initial_dir: Option<String>, proxy: Option<Proxy>) -> FilesAppOptions {
        let home = model::detect_home_dir();
        let trash = ops::default_trash_root(&home);
        let cfg_path = FilesConfig::default_path();
        let config = cfg_path
            .as_deref()
            .map(FilesConfig::load_file)
            .unwrap_or_default();
        FilesAppOptions {
            initial_dir,
            home_dir: Some(home),
            trash_root: Some(trash),
            config,
            config_path: cfg_path,
            proxy,
            opener: Box::new(SystemFileOpener::new()),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ClipboardMode {
    Copy,
    Cut,
}

#[derive(Clone, Debug)]
struct FileClipboard {
    mode: ClipboardMode,
    paths: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CreateKind {
    Folder,
    File,
}

#[derive(Clone, Debug)]
struct CreateDialog {
    kind: CreateKind,
    name: String,
    error: Option<String>,
    focus_requested: bool,
}

#[derive(Clone, Debug)]
struct InlineRename {
    target_path: String,
    original_name: String,
    draft: String,
    focus_requested: bool,
}

#[derive(Clone, Debug)]
struct PropertiesDialog {
    path: String,
    name: String,
    is_dir: bool,
    is_symlink: bool,
    symlink_target: Option<String>,
    type_label: &'static str,
    size: u64,
    modified_secs: i64,
    uid: u32,
    gid: u32,
    nlink: u64,
    original_mode: u32,
    edit_mode: u32,
    trash_original: Option<String>,
    trash_deleted: Option<String>,
    error: Option<String>,
}

#[derive(Clone, Debug)]
enum ConfirmModal {
    PermanentDelete {
        paths: Vec<String>,
        from_trash: bool,
        summary: String,
    },
    EmptyTrash {
        count: usize,
    },
}

#[derive(Clone, Debug)]
enum DragMode {
    None,
    ArmedItem {
        origin: Point,
        paths: Vec<String>,
    },
    DraggingItems {
        paths: Vec<String>,
        cursor: Point,
    },
    ArmedRubberBand {
        origin: Point,
        additive: bool,
        base_selection: Vec<String>,
    },
    RubberBand {
        origin: Point,
        current: Point,
        additive: bool,
        base_selection: Vec<String>,
    },
}

#[derive(Clone, Debug)]
struct ContextMenuState {
    open: bool,
    anchor: RectF,
    target_path: Option<String>,
}

/// Interactive graphical file manager implementing [`fe_ui::App`].
pub struct FilesApp {
    home_dir: String,
    trash_root: String,
    config: FilesConfig,
    config_path: Option<String>,
    opener: Box<dyn FileOpener>,

    // Navigation & places
    current_dir: String,
    in_trash: bool,
    back_stack: Vec<String>,
    forward_stack: Vec<String>,
    places: Vec<Place>,
    trash_count: usize,

    // Location & search bars
    location_editing: bool,
    location_text: String,
    location_focus_requested: bool,
    search_query: String,
    search_active_gen: u64,
    search_running: bool,
    search_truncated: bool,
    search_focus_requested: bool,
    search_worker: SearchWorker,

    // Directory entries & selection
    entries: Vec<FileEntry>,
    load_error: Option<String>,
    selected_paths: Vec<String>,
    selected_set: BTreeSet<String>,
    selected_bytes: u64,
    current_dir_free_space: Option<u64>,
    search_field_id: Option<Id>,
    focus_index: Option<usize>,
    anchor_index: Option<usize>,
    last_mtime_token: Option<(i64, u64)>,
    last_mtime_check: Instant,
    last_disk_check: Instant,

    // Background workers & clipboard
    ops: OpManager,
    thumbs: ThumbCache,
    last_op_running: bool,
    conflict_apply_all: bool,
    clipboard: Option<FileClipboard>,

    // Transient interactive states
    inline_rename: Option<InlineRename>,
    create_dialog: Option<CreateDialog>,
    properties_dialog: Option<PropertiesDialog>,
    confirm_modal: Option<ConfirmModal>,
    context_menu: ContextMenuState,
    more_menu_open: bool,
    banner_message: Option<(String, bool)>,
    drag: DragMode,
    hover_drop_target: Option<String>,
    sidebar_dragging: bool,
    sidebar_drag_start_x: f32,
    sidebar_drag_start_w: f32,

    // Layout bookkeeping for keyboard/pointer/testing
    last_window_size: Size,
    last_viewport_rect: RectF,
    last_icon_cols: usize,
    visible_item_rects: Vec<(usize, RectF)>,
    drop_target_rects: Vec<(String, RectF, bool)>,
}

impl FilesApp {
    /// Creates a new [`FilesApp`] and loads the starting directory immediately.
    pub fn new(opts: FilesAppOptions) -> FilesApp {
        let home_dir = opts
            .home_dir
            .map(|h| model::normalize_dir_path(&h))
            .unwrap_or_else(model::detect_home_dir);
        let trash_root = opts
            .trash_root
            .map(|t| model::normalize_dir_path(&t))
            .unwrap_or_else(|| ops::default_trash_root(&home_dir));
        let start_dir = opts
            .initial_dir
            .map(|d| model::expand_user_path(&d, &home_dir))
            .unwrap_or_else(|| home_dir.clone());
        let in_trash = start_dir == trash_root;

        let ops = OpManager::new(opts.proxy.clone());
        let thumbs = ThumbCache::new(opts.proxy.clone());
        let search_worker = SearchWorker::new(opts.proxy);
        let places = model::build_places(&home_dir, &trash_root);

        let now = Instant::now();
        let mut app = FilesApp {
            home_dir,
            trash_root,
            config: opts.config,
            config_path: opts.config_path,
            opener: opts.opener,

            current_dir: start_dir.clone(),
            in_trash,
            back_stack: Vec::new(),
            forward_stack: Vec::new(),
            places,
            trash_count: 0,

            location_editing: false,
            location_text: start_dir,
            location_focus_requested: false,
            search_query: String::new(),
            search_active_gen: 0,
            search_running: false,
            search_truncated: false,
            search_focus_requested: false,
            search_worker,

            entries: Vec::new(),
            load_error: None,
            selected_paths: Vec::new(),
            selected_set: BTreeSet::new(),
            selected_bytes: 0,
            current_dir_free_space: None,
            search_field_id: None,
            focus_index: None,
            anchor_index: None,
            last_mtime_token: None,
            last_mtime_check: now,
            last_disk_check: now,

            ops,
            thumbs,
            last_op_running: false,
            conflict_apply_all: false,
            clipboard: None,

            inline_rename: None,
            create_dialog: None,
            properties_dialog: None,
            confirm_modal: None,
            context_menu: ContextMenuState {
                open: false,
                anchor: RectF::new(0.0, 0.0, 0.0, 0.0),
                target_path: None,
            },
            more_menu_open: false,
            banner_message: None,
            drag: DragMode::None,
            hover_drop_target: None,
            sidebar_dragging: false,
            sidebar_drag_start_x: 0.0,
            sidebar_drag_start_w: DEFAULT_SIDEBAR_WIDTH,

            last_window_size: Size::new(1040.0, 660.0),
            last_viewport_rect: RectF::new(0.0, 0.0, 0.0, 0.0),
            last_icon_cols: 4,
            visible_item_rects: Vec::new(),
            drop_target_rects: Vec::new(),
        };
        app.refresh_trash_count();
        app.reload_current_dir();
        app
    }

    /// Returns the currently displayed directory path (or Trash root in Trash view).
    pub fn current_dir(&self) -> &str {
        &self.current_dir
    }

    /// Returns whether the Trash location is currently open.
    pub fn is_in_trash(&self) -> bool {
        self.in_trash
    }

    /// Returns the active entries currently displayed in the main pane.
    pub fn entries(&self) -> &[FileEntry] {
        &self.entries
    }

    /// Returns the list of currently selected full paths.
    pub fn selected_paths(&self) -> &[String] {
        &self.selected_paths
    }

    /// Returns the active [`FilesConfig`].
    pub fn config(&self) -> &FilesConfig {
        &self.config
    }

    /// Returns whether the breadcrumb bar is currently in text-editing mode (`Ctrl+L`).
    pub fn is_location_editing(&self) -> bool {
        self.location_editing
    }

    /// Returns the current search query string.
    pub fn search_query(&self) -> &str {
        &self.search_query
    }

    /// Returns whether a background search is active.
    pub fn is_search_running(&self) -> bool {
        self.search_running
    }

    /// Returns a snapshot of the background file operations manager.
    pub fn op_progress(&self) -> OpProgress {
        self.ops.snapshot()
    }

    /// Returns the current load error message, if opening the folder failed.
    pub fn load_error(&self) -> Option<&str> {
        self.load_error.as_deref()
    }

    /// Returns the current status/error banner text, if visible.
    pub fn banner_message(&self) -> Option<&str> {
        self.banner_message.as_ref().map(|(m, _)| m.as_str())
    }

    /// Returns the thumbnail cache handle (useful for tests).
    pub fn thumb_cache(&self) -> &ThumbCache {
        &self.thumbs
    }

    /// Returns the last rendered file viewport rectangle (useful for tests).
    pub fn last_viewport_rect(&self) -> RectF {
        self.last_viewport_rect
    }

    /// Returns the sidebar places currently populated.
    pub fn places(&self) -> &[Place] {
        &self.places
    }

    /// Returns whether the Properties dialog is currently open.
    pub fn is_properties_open(&self) -> bool {
        self.properties_dialog.is_some()
    }

    /// Returns whether an inline rename editor is currently active.
    pub fn is_renaming(&self) -> bool {
        self.inline_rename.is_some()
    }

    /// Navigates to `target_dir`, updating back/forward history and refreshing entries.
    pub fn navigate_to(&mut self, target_dir: &str) {
        let norm = model::expand_user_path(target_dir, &self.home_dir);
        let target_is_trash = norm == self.trash_root;

        if !target_is_trash {
            match fs::metadata(&norm) {
                Ok(meta) if meta.is_dir() => {}
                Ok(_) => {
                    self.set_error(format!("\"{norm}\" is a file, not a folder."));
                    return;
                }
                Err(e) => {
                    self.set_error(ops::format_op_error("open folder", &norm, e));
                    return;
                }
            }
        }

        if norm != self.current_dir || target_is_trash != self.in_trash {
            self.back_stack.push(self.current_dir.clone());
            self.forward_stack.clear();
            self.current_dir = norm.clone();
            self.in_trash = target_is_trash;
        }
        self.location_editing = false;
        self.location_text = self.current_dir.clone();
        self.clear_search();
        self.inline_rename = None;
        self.clear_selection();
        self.focus_index = None;
        self.anchor_index = None;
        self.thumbs.clear_pending();
        self.reload_current_dir();
    }

    /// Navigates to the Trash view.
    pub fn open_trash(&mut self) {
        let trash = self.trash_root.clone();
        self.navigate_to(&trash);
    }

    /// Navigates backward in folder history.
    pub fn go_back(&mut self) {
        if let Some(prev) = self.back_stack.pop() {
            self.forward_stack.push(self.current_dir.clone());
            self.current_dir = prev.clone();
            self.in_trash = self.current_dir == self.trash_root;
            self.location_editing = false;
            self.location_text = prev;
            self.clear_search();
            self.clear_selection();
            self.focus_index = None;
            self.anchor_index = None;
            self.thumbs.clear_pending();
            self.reload_current_dir();
        }
    }

    /// Navigates forward in folder history.
    pub fn go_forward(&mut self) {
        if let Some(next) = self.forward_stack.pop() {
            self.back_stack.push(self.current_dir.clone());
            self.current_dir = next.clone();
            self.in_trash = self.current_dir == self.trash_root;
            self.location_editing = false;
            self.location_text = next;
            self.clear_search();
            self.clear_selection();
            self.focus_index = None;
            self.anchor_index = None;
            self.thumbs.clear_pending();
            self.reload_current_dir();
        }
    }

    /// Navigates to the parent folder (or Home from Trash).
    pub fn go_up(&mut self) {
        if self.in_trash {
            let home = self.home_dir.clone();
            self.navigate_to(&home);
            return;
        }
        if let Some(parent) = path::parent(&self.current_dir) {
            let p = String::from(parent);
            if p != self.current_dir {
                self.navigate_to(&p);
            }
        }
    }

    /// Reloads the active folder (or Trash listing) from disk while preserving valid selection.
    pub fn reload_current_dir(&mut self) {
        if !self.search_query.trim().is_empty() && !self.in_trash {
            self.start_background_search();
            return;
        }
        let res = if self.in_trash {
            model::load_trash_entries(&self.trash_root)
        } else {
            model::load_directory(&self.current_dir, self.config.show_hidden)
        };
        match res {
            Ok(mut list) => {
                model::sort_entries(
                    &mut list,
                    self.config.sort_column,
                    self.config.sort_ascending,
                    self.config.folders_first,
                );
                self.entries = list;
                self.load_error = None;
                self.prune_selection();
            }
            Err(err) => {
                self.entries.clear();
                self.load_error = Some(err);
                self.clear_selection();
                self.focus_index = None;
                self.anchor_index = None;
            }
        }
        self.current_dir_free_space = model::volume_space(&self.current_dir).map(|(free, _)| free);
        self.last_mtime_token = model::folder_mtime_token(&self.current_dir, self.in_trash);
        self.last_mtime_check = Instant::now();
        self.refresh_trash_count();
    }

    fn refresh_trash_count(&mut self) {
        self.trash_count = ops::list_trash(&self.trash_root)
            .map(|v| v.len())
            .unwrap_or(0);
    }

    fn refresh_places(&mut self) {
        self.places = model::build_places(&self.home_dir, &self.trash_root);
        self.last_disk_check = Instant::now();
    }

    fn save_config(&self) {
        if let Some(ref p) = self.config_path {
            let _ = self.config.save_file(p);
        }
    }

    fn set_error(&mut self, msg: String) {
        self.banner_message = Some((msg, true));
    }

    fn set_notice(&mut self, msg: String) {
        self.banner_message = Some((msg, false));
    }

    fn clear_search(&mut self) {
        if !self.search_query.is_empty() || self.search_running {
            self.search_query.clear();
            self.search_worker.clear();
            self.search_running = false;
            self.search_truncated = false;
            self.search_active_gen = 0;
        }
    }

    fn start_background_search(&mut self) {
        if self.in_trash {
            let q = self.search_query.trim().to_ascii_lowercase();
            let all = model::load_trash_entries(&self.trash_root).unwrap_or_default();
            let mut filtered: Vec<FileEntry> = if q.is_empty() {
                all
            } else {
                all.into_iter()
                    .filter(|e| e.name_lower.contains(&q))
                    .collect()
            };
            model::sort_entries(
                &mut filtered,
                self.config.sort_column,
                self.config.sort_ascending,
                self.config.folders_first,
            );
            self.entries = filtered;
            self.search_running = false;
            self.search_truncated = false;
            self.prune_selection();
            return;
        }

        let q = self.search_query.clone();
        if q.trim().is_empty() {
            self.search_worker.clear();
            self.search_running = false;
            self.search_truncated = false;
            self.reload_current_dir();
            return;
        }
        let generation =
            self.search_worker
                .start(self.current_dir.clone(), q, self.config.show_hidden);
        self.search_active_gen = generation;
        self.search_running = true;
        self.search_truncated = false;
    }

    fn poll_background_state(&mut self) {
        // 1. Poll search results when a search query is active.
        if !self.search_query.trim().is_empty() && !self.in_trash && self.search_active_gen > 0 {
            let snap = self.search_worker.snapshot();
            if snap.generation == self.search_active_gen {
                let changed = snap.results.len() != self.entries.len()
                    || snap.running != self.search_running
                    || snap.truncated != self.search_truncated;
                if changed {
                    let mut list = snap.results;
                    model::sort_entries(
                        &mut list,
                        self.config.sort_column,
                        self.config.sort_ascending,
                        self.config.folders_first,
                    );
                    self.entries = list;
                    self.search_running = snap.running;
                    self.search_truncated = snap.truncated;
                    self.load_error = None;
                    self.prune_selection();
                }
            }
        }

        // 2. Detect completion of background file operations.
        let op = self.ops.snapshot();
        if self.last_op_running && !op.running {
            self.last_op_running = false;
            self.conflict_apply_all = false;
            if let Some(err) = op.error {
                self.set_error(err);
            } else if let Some(summary) = op.summary {
                self.set_notice(summary);
            }
            self.reload_current_dir();
            self.refresh_places();
        } else if op.running {
            self.last_op_running = true;
        }

        // 3. Live folder refresh via directory mtime polling.
        if self.search_query.trim().is_empty()
            && self.last_mtime_check.elapsed() >= LIVE_REFRESH_INTERVAL
        {
            self.last_mtime_check = Instant::now();
            let token = model::folder_mtime_token(&self.current_dir, self.in_trash);
            if token != self.last_mtime_token {
                self.reload_current_dir();
            }
        }

        // 4. Periodic disk space refresh.
        if self.last_disk_check.elapsed() >= DISK_REFRESH_INTERVAL {
            self.refresh_places();
        }
    }

    fn clear_selection(&mut self) {
        self.selected_paths.clear();
        self.selected_set.clear();
        self.selected_bytes = 0;
    }

    fn recompute_selection_cache(&mut self) {
        self.selected_set.clear();
        for p in &self.selected_paths {
            self.selected_set.insert(p.clone());
        }
        self.selected_bytes = self
            .entries
            .iter()
            .filter(|e| !e.is_dir && self.selected_set.contains(&e.path))
            .map(|e| e.size)
            .sum();
    }

    fn prune_selection(&mut self) {
        if !self.selected_paths.is_empty() {
            let present: BTreeSet<&str> = self.entries.iter().map(|e| e.path.as_str()).collect();
            self.selected_paths.retain(|p| present.contains(p.as_str()));
        }
        self.recompute_selection_cache();
        if let Some(idx) = self.focus_index
            && idx >= self.entries.len()
        {
            self.focus_index = self.entries.len().checked_sub(1);
        }
        if let Some(idx) = self.anchor_index
            && idx >= self.entries.len()
        {
            self.anchor_index = self.entries.len().checked_sub(1);
        }
    }

    fn is_selected(&self, path: &str) -> bool {
        self.selected_set.contains(path)
    }

    fn select_single(&mut self, idx: usize) {
        if let Some(ent) = self.entries.get(idx) {
            let path = ent.path.clone();
            let bytes = if ent.is_dir { 0 } else { ent.size };
            self.selected_paths.clear();
            self.selected_set.clear();
            self.selected_paths.push(path.clone());
            self.selected_set.insert(path);
            self.selected_bytes = bytes;
            self.focus_index = Some(idx);
            self.anchor_index = Some(idx);
        }
    }

    fn toggle_select(&mut self, idx: usize) {
        if let Some(ent) = self.entries.get(idx) {
            let path = ent.path.clone();
            let bytes = if ent.is_dir { 0 } else { ent.size };
            if self.selected_set.remove(&path) {
                if let Some(pos) = self.selected_paths.iter().position(|p| p == &path) {
                    self.selected_paths.remove(pos);
                }
                self.selected_bytes = self.selected_bytes.saturating_sub(bytes);
            } else {
                self.selected_set.insert(path.clone());
                self.selected_paths.push(path);
                self.selected_bytes = self.selected_bytes.saturating_add(bytes);
            }
            self.focus_index = Some(idx);
            self.anchor_index = Some(idx);
        }
    }

    fn select_range(&mut self, idx: usize, additive: bool) {
        if self.entries.is_empty() {
            return;
        }
        let anchor = self.anchor_index.unwrap_or(0).min(self.entries.len() - 1);
        let target = idx.min(self.entries.len() - 1);
        let (lo, hi) = if anchor <= target {
            (anchor, target)
        } else {
            (target, anchor)
        };
        if !additive {
            self.clear_selection();
        }
        for i in lo..=hi {
            let ent = &self.entries[i];
            if self.selected_set.insert(ent.path.clone()) {
                self.selected_paths.push(ent.path.clone());
                if !ent.is_dir {
                    self.selected_bytes = self.selected_bytes.saturating_add(ent.size);
                }
            }
        }
        self.focus_index = Some(target);
    }

    fn select_all(&mut self) {
        self.selected_paths.clear();
        self.selected_set.clear();
        self.selected_bytes = 0;
        self.selected_paths.reserve(self.entries.len());
        for ent in &self.entries {
            self.selected_paths.push(ent.path.clone());
            self.selected_set.insert(ent.path.clone());
            if !ent.is_dir {
                self.selected_bytes = self.selected_bytes.saturating_add(ent.size);
            }
        }
        if !self.entries.is_empty() && self.focus_index.is_none() {
            self.focus_index = Some(0);
            self.anchor_index = Some(0);
        }
    }

    fn select_by_path(&mut self, target_path: &str) {
        if let Some(idx) = self.entries.iter().position(|e| e.path == target_path) {
            self.select_single(idx);
        }
    }

    fn activate_entry(&mut self, idx: usize) {
        let Some(entry) = self.entries.get(idx).cloned() else {
            return;
        };
        if self.in_trash {
            self.open_properties_for(&entry.path);
            return;
        }
        if entry.is_dir {
            self.navigate_to(&entry.path);
        } else if let Err(err) = self.opener.open(&entry.path) {
            self.set_error(err);
        }
    }

    fn toggle_hidden(&mut self) {
        self.config.show_hidden = !self.config.show_hidden;
        self.save_config();
        self.reload_current_dir();
    }

    fn set_view_mode(&mut self, mode: ViewMode) {
        if self.config.view_mode != mode {
            self.config.view_mode = mode;
            self.save_config();
        }
    }

    fn click_sort_column(&mut self, col: SortColumn) {
        if self.config.sort_column == col {
            self.config.sort_ascending = !self.config.sort_ascending;
        } else {
            self.config.sort_column = col;
            self.config.sort_ascending = true;
        }
        model::sort_entries(
            &mut self.entries,
            self.config.sort_column,
            self.config.sort_ascending,
            self.config.folders_first,
        );
        self.save_config();
    }

    fn begin_inline_rename(&mut self) {
        if self.in_trash {
            return;
        }
        let target = self.selected_paths.first().cloned().or_else(|| {
            self.focus_index
                .and_then(|i| self.entries.get(i))
                .map(|e| e.path.clone())
        });
        let Some(path) = target else { return };
        let Some(ent) = self.entries.iter().find(|e| e.path == path) else {
            return;
        };
        self.inline_rename = Some(InlineRename {
            target_path: ent.path.clone(),
            original_name: ent.name.clone(),
            draft: ent.name.clone(),
            focus_requested: true,
        });
    }

    fn commit_inline_rename(&mut self) {
        let Some(ren) = self.inline_rename.take() else {
            return;
        };
        let trimmed = ren.draft.trim();
        if trimmed.is_empty() || trimmed == ren.original_name {
            return;
        }
        let parent = path::parent(&ren.target_path)
            .map(String::from)
            .unwrap_or_else(|| self.current_dir.clone());
        match ops::rename_entry(&parent, &ren.original_name, trimmed) {
            Ok(new_path) => {
                self.reload_current_dir();
                self.select_by_path(&new_path);
                self.set_notice(format!("Renamed to \"{trimmed}\"."));
            }
            Err(err) => {
                self.set_error(err);
            }
        }
    }

    fn open_create_dialog(&mut self, kind: CreateKind) {
        if self.in_trash {
            return;
        }
        self.create_dialog = Some(CreateDialog {
            kind,
            name: String::new(),
            error: None,
            focus_requested: true,
        });
    }

    fn commit_create_dialog(&mut self) {
        let Some(mut dlg) = self.create_dialog.take() else {
            return;
        };
        let res = match dlg.kind {
            CreateKind::Folder => ops::create_folder(&self.current_dir, &dlg.name),
            CreateKind::File => ops::create_empty_file(&self.current_dir, &dlg.name),
        };
        match res {
            Ok(new_path) => {
                self.reload_current_dir();
                self.select_by_path(&new_path);
            }
            Err(err) => {
                dlg.error = Some(err);
                self.create_dialog = Some(dlg);
            }
        }
    }

    fn copy_selected(&mut self) {
        if self.in_trash || self.selected_paths.is_empty() {
            return;
        }
        let n = self.selected_paths.len();
        self.clipboard = Some(FileClipboard {
            mode: ClipboardMode::Copy,
            paths: self.selected_paths.clone(),
        });
        self.set_notice(format!(
            "Copied {n} {}.",
            if n == 1 { "item" } else { "items" }
        ));
    }

    fn cut_selected(&mut self) {
        if self.in_trash || self.selected_paths.is_empty() {
            return;
        }
        let n = self.selected_paths.len();
        self.clipboard = Some(FileClipboard {
            mode: ClipboardMode::Cut,
            paths: self.selected_paths.clone(),
        });
        self.set_notice(format!(
            "Cut {n} {} for moving.",
            if n == 1 { "item" } else { "items" }
        ));
    }

    fn paste_into_current(&mut self) {
        if self.in_trash {
            return;
        }
        let Some(clip) = self.clipboard.clone() else {
            return;
        };
        if clip.paths.is_empty() {
            return;
        }
        let res = match clip.mode {
            ClipboardMode::Copy => self.ops.start_copy(clip.paths, self.current_dir.clone()),
            ClipboardMode::Cut => {
                let r = self.ops.start_move(clip.paths, self.current_dir.clone());
                if r.is_ok() {
                    self.clipboard = None;
                }
                r
            }
        };
        match res {
            Ok(_) => self.last_op_running = true,
            Err(err) => self.set_error(err),
        }
    }

    fn duplicate_selected(&mut self) {
        if self.in_trash || self.selected_paths.is_empty() {
            return;
        }
        match self.ops.start_duplicate(self.selected_paths.clone()) {
            Ok(_) => self.last_op_running = true,
            Err(err) => self.set_error(err),
        }
    }

    fn trash_selected(&mut self) {
        if self.selected_paths.is_empty() {
            return;
        }
        if self.in_trash {
            self.request_permanent_delete_selected();
            return;
        }
        match self
            .ops
            .start_trash(self.selected_paths.clone(), self.trash_root.clone())
        {
            Ok(_) => self.last_op_running = true,
            Err(err) => self.set_error(err),
        }
    }

    fn restore_selected_from_trash(&mut self) {
        if !self.in_trash || self.selected_paths.is_empty() {
            return;
        }
        let names: Vec<String> = self
            .entries
            .iter()
            .filter(|e| self.is_selected(&e.path))
            .map(|e| e.name.clone())
            .collect();
        if names.is_empty() {
            return;
        }
        match self
            .ops
            .start_restore(names, self.trash_root.clone(), self.home_dir.clone())
        {
            Ok(_) => self.last_op_running = true,
            Err(err) => self.set_error(err),
        }
    }

    fn request_permanent_delete_selected(&mut self) {
        if self.selected_paths.is_empty() {
            return;
        }
        let n = self.selected_paths.len();
        let summary = if n == 1 {
            let name = path::file_name(&self.selected_paths[0]).unwrap_or(&self.selected_paths[0]);
            format!("Permanently delete \"{name}\"? This cannot be undone and skips Trash.")
        } else {
            format!("Permanently delete {n} selected items? This cannot be undone and skips Trash.")
        };
        self.confirm_modal = Some(ConfirmModal::PermanentDelete {
            paths: self.selected_paths.clone(),
            from_trash: self.in_trash,
            summary,
        });
    }

    fn request_empty_trash(&mut self) {
        self.refresh_trash_count();
        if self.trash_count == 0 {
            self.set_notice(String::from("Trash is already empty."));
            return;
        }
        self.confirm_modal = Some(ConfirmModal::EmptyTrash {
            count: self.trash_count,
        });
    }

    fn open_properties_for(&mut self, target_path: &str) {
        let trash_info = self
            .entries
            .iter()
            .find(|e| e.path == target_path)
            .and_then(|e| e.trash_info.clone());
        let name = path::file_name(target_path)
            .map(String::from)
            .unwrap_or_else(|| String::from(target_path));
        let Some(ent) = model::stat_entry(String::from(target_path), name, trash_info, None) else {
            self.set_error(format!("Could not read properties for \"{target_path}\"."));
            return;
        };
        let perm_bits = ent.mode & 0o7777;
        self.properties_dialog = Some(PropertiesDialog {
            path: ent.path,
            name: ent.name,
            is_dir: ent.is_dir,
            is_symlink: ent.is_symlink,
            symlink_target: ent.symlink_target,
            type_label: ent.type_label,
            size: ent.size,
            modified_secs: ent.modified_secs,
            uid: ent.uid,
            gid: ent.gid,
            nlink: ent.nlink,
            original_mode: perm_bits,
            edit_mode: perm_bits,
            trash_original: ent
                .trash_info
                .as_ref()
                .and_then(|t| t.original_path.clone()),
            trash_deleted: ent
                .trash_info
                .as_ref()
                .and_then(|t| t.deletion_date.clone()),
            error: None,
        });
    }

    fn execute_drop(&mut self, sources: Vec<String>, dest_dir: String, is_trash: bool, copy: bool) {
        if sources.is_empty() {
            return;
        }
        let res = if is_trash {
            self.ops.start_trash(sources, self.trash_root.clone())
        } else if copy {
            self.ops.start_copy(sources, dest_dir)
        } else {
            self.ops.start_move(sources, dest_dir)
        };
        match res {
            Ok(_) => self.last_op_running = true,
            Err(err) => self.set_error(err),
        }
    }

    fn has_modal_or_text_capture(&self) -> bool {
        self.location_editing
            || self.inline_rename.is_some()
            || self.create_dialog.is_some()
            || self.properties_dialog.is_some()
            || self.confirm_modal.is_some()
            || self.ops.snapshot().conflict.is_some()
    }

    fn has_blocking_modal(&self) -> bool {
        self.create_dialog.is_some()
            || self.properties_dialog.is_some()
            || self.confirm_modal.is_some()
            || self.ops.snapshot().conflict.is_some()
    }

    fn handle_keyboard(&mut self, ui: &mut Ui<'_>) {
        // Check whether search field currently owns focus using its actual fe-ui widget Id.
        let search_id = self
            .search_field_id
            .unwrap_or_else(|| ui.make_id(("text_field", "search")));
        let search_focused = ui.is_focused(search_id);
        let blocking_modal = self.has_blocking_modal();

        let keys: Vec<_> = ui.input().keys.clone();
        for ev in keys {
            if !matches!(ev.action, KeyAction::Pressed | KeyAction::Repeated) {
                continue;
            }
            let m = ev.modifiers;

            // Global shortcuts that work from main view or search/location bars,
            // but must not hijack focus while a modal dialog is open.
            if !blocking_modal && m.ctrl && !m.alt && !m.shift && ev.code == KEY_L {
                self.location_editing = true;
                self.location_text = self.current_dir.clone();
                self.location_focus_requested = true;
                continue;
            }
            if !blocking_modal && m.ctrl && !m.alt && !m.shift && ev.code == KEY_F {
                self.location_editing = false;
                self.search_focus_requested = true;
                continue;
            }

            if ev.code == KEY_ESC {
                if self.context_menu.open {
                    self.context_menu.open = false;
                    continue;
                }
                if self.more_menu_open {
                    self.more_menu_open = false;
                    continue;
                }
                if self.location_editing {
                    self.location_editing = false;
                    self.location_text = self.current_dir.clone();
                    continue;
                }
                if self.inline_rename.is_some() {
                    self.inline_rename = None;
                    continue;
                }
                if self.create_dialog.is_some() {
                    self.create_dialog = None;
                    continue;
                }
                if self.properties_dialog.is_some() {
                    self.properties_dialog = None;
                    continue;
                }
                if self.confirm_modal.is_some() {
                    self.confirm_modal = None;
                    continue;
                }
                if !self.search_query.is_empty() {
                    self.clear_search();
                    self.reload_current_dir();
                    continue;
                }
                if !self.selected_paths.is_empty() {
                    self.clear_selection();
                    continue;
                }
            }

            if self.has_modal_or_text_capture() || search_focused {
                continue;
            }

            // Navigation shortcuts.
            if m.alt && !m.ctrl && ev.code == KEY_LEFT {
                self.go_back();
                continue;
            }
            if m.alt && !m.ctrl && ev.code == KEY_RIGHT {
                self.go_forward();
                continue;
            }
            if m.alt && !m.ctrl && ev.code == KEY_UP {
                self.go_up();
                continue;
            }
            if m.alt && !m.ctrl && (ev.code == KEY_ENTER || ev.code == KEY_KPENTER) {
                if let Some(p) = self.selected_paths.first().cloned() {
                    self.open_properties_for(&p);
                } else {
                    let cur = self.current_dir.clone();
                    self.open_properties_for(&cur);
                }
                continue;
            }
            if !m.ctrl && !m.alt && ev.code == KEY_BACKSPACE {
                self.go_up();
                continue;
            }
            if ev.code == KEY_F5 || (m.ctrl && !m.alt && !m.shift && ev.code == KEY_R) {
                self.reload_current_dir();
                self.refresh_places();
                continue;
            }
            if m.ctrl && !m.alt && !m.shift && ev.code == KEY_H {
                self.toggle_hidden();
                continue;
            }
            if m.ctrl && m.shift && !m.alt && ev.code == KEY_N {
                self.open_create_dialog(CreateKind::Folder);
                continue;
            }
            if m.ctrl && !m.alt && !m.shift && ev.code == KEY_A {
                self.select_all();
                continue;
            }
            if m.ctrl && !m.alt && !m.shift && ev.code == KEY_C {
                self.copy_selected();
                continue;
            }
            if m.ctrl && !m.alt && !m.shift && ev.code == KEY_X {
                self.cut_selected();
                continue;
            }
            if m.ctrl && !m.alt && !m.shift && ev.code == KEY_V {
                self.paste_into_current();
                continue;
            }
            if m.ctrl && !m.alt && !m.shift && ev.code == KEY_D {
                self.duplicate_selected();
                continue;
            }
            if !m.ctrl && !m.alt && ev.code == KEY_F2 {
                self.begin_inline_rename();
                continue;
            }
            if !m.ctrl && !m.alt && ev.code == KEY_DELETE {
                if m.shift {
                    self.request_permanent_delete_selected();
                } else {
                    self.trash_selected();
                }
                continue;
            }
            if !m.ctrl && !m.alt && (ev.code == KEY_ENTER || ev.code == KEY_KPENTER) {
                if let Some(idx) = self.focus_index {
                    self.activate_entry(idx);
                } else if let Some(first_path) = self.selected_paths.first()
                    && let Some(idx) = self.entries.iter().position(|e| &e.path == first_path)
                {
                    self.activate_entry(idx);
                }
                continue;
            }

            // Arrow / Home / End / Page navigation.
            if !m.ctrl && !m.alt && !self.entries.is_empty() {
                let len = self.entries.len();
                let cur = self.focus_index.unwrap_or(0).min(len - 1);
                let step_row = match self.config.view_mode {
                    ViewMode::List => 1usize,
                    ViewMode::Icons => self.last_icon_cols.max(1),
                };
                let next_opt = match ev.code {
                    KEY_DOWN => Some((cur + step_row).min(len - 1)),
                    KEY_UP => Some(cur.saturating_sub(step_row)),
                    KEY_RIGHT if self.config.view_mode == ViewMode::Icons => {
                        Some((cur + 1).min(len - 1))
                    }
                    KEY_LEFT if self.config.view_mode == ViewMode::Icons => {
                        Some(cur.saturating_sub(1))
                    }
                    KEY_HOME => Some(0),
                    KEY_END => Some(len - 1),
                    KEY_PAGEDOWN => Some((cur + step_row * 8).min(len - 1)),
                    KEY_PAGEUP => Some(cur.saturating_sub(step_row * 8)),
                    _ => None,
                };
                if let Some(next_idx) = next_opt {
                    if self.focus_index.is_none() {
                        let initial = if ev.code == KEY_END { len - 1 } else { 0 };
                        self.select_single(initial);
                    } else if m.shift {
                        self.select_range(next_idx, false);
                    } else {
                        self.select_single(next_idx);
                    }
                }
            }
        }
    }

    fn draw_toolbar(&mut self, ui: &mut Ui<'_>, rect: RectF) {
        let colors = *ui.colors();
        let metrics = *ui.metrics();
        let fonts = *ui.fonts();

        ui.painter().fill_rect(rect, colors.surface2);
        ui.painter()
            .hline(rect.x, rect.bottom() - 1.0, rect.w, colors.line);

        let pad = 8.0;
        let btn_sz = 30.0;
        let btn_y = rect.y + (rect.h - btn_sz) * 0.5;
        let mut x = rect.x + pad;

        // Back / Forward / Up / Refresh buttons.
        let nav_specs = [
            (
                "files_back",
                "arrow-left",
                "Back",
                !self.back_stack.is_empty(),
            ),
            (
                "files_fwd",
                "arrow-right",
                "Forward",
                !self.forward_stack.is_empty(),
            ),
            (
                "files_up",
                "arrow-up",
                "Up",
                self.in_trash || self.current_dir != "/",
            ),
            ("files_refresh", "refresh", "Refresh", true),
        ];
        for (idx, (id_key, icon, tip, enabled)) in nav_specs.iter().enumerate() {
            let r = RectF::new(x, btn_y, btn_sz, btn_sz);
            let id = ui.make_id(*id_key);
            let resp = if *enabled {
                ui.interact(id, r, true)
            } else {
                fe_ui::Response::default()
            };
            ui.record_widget(id, "icon_button", *tip, r);
            if resp.hovered && *enabled {
                ui.set_pointer(PointerShape::Hand);
                ui.painter()
                    .fill_round_rect(r, metrics.radius_small, colors.hover);
            }
            let ic = if !*enabled {
                colors.text3
            } else if resp.pressed {
                colors.accent
            } else {
                colors.text
            };
            let ir = RectF::new(r.x + 7.0, r.y + 7.0, 16.0, 16.0);
            ui.painter().icon(*icon, ir, ic);
            if resp.clicked && *enabled {
                match idx {
                    0 => self.go_back(),
                    1 => self.go_forward(),
                    2 => self.go_up(),
                    3 => {
                        self.reload_current_dir();
                        self.refresh_places();
                    }
                    _ => {}
                }
            }
            x += btn_sz + 3.0;
        }

        x += 5.0;

        // Right-side controls: search field, list/icons toggle, hidden toggle, new folder, more menu.
        let right_btns_w = btn_sz * 5.0 + 3.0 * 4.0;
        let search_w = (rect.w * 0.24).clamp(130.0, 230.0);
        let right_start = (rect.right() - pad - right_btns_w - 8.0 - search_w).max(x + 120.0);
        let loc_w = (right_start - x - 8.0).max(100.0);
        let loc_rect = RectF::new(x, btn_y, loc_w, btn_sz);

        // Location bar: breadcrumb pills OR editable path field (Ctrl+L).
        if self.location_editing {
            let mut commit_path: Option<String> = None;
            ui.with_rect(loc_rect, StackLayout::row(0.0), |ui| {
                let loc_id = ui.make_id(("text_field", "Location"));
                if self.location_focus_requested {
                    ui.request_focus(loc_id);
                    self.location_focus_requested = false;
                }
                let opts = TextFieldOptions {
                    placeholder: "Enter folder path...",
                    icon: Some("folder"),
                    clear_button: false,
                    password: false,
                };
                let resp = ui.text_field_with("Location", &mut self.location_text, &opts);
                if resp.focused
                    && (ui.input().key_pressed(KEY_ENTER) || ui.input().key_pressed(KEY_KPENTER))
                {
                    commit_path = Some(self.location_text.clone());
                }
            });
            if let Some(p) = commit_path {
                self.navigate_to(&p);
            }
        } else {
            ui.painter()
                .fill_round_rect(loc_rect, metrics.radius_small, colors.surface);
            ui.painter()
                .stroke_round_rect(loc_rect, metrics.radius_small, 1.0, colors.line);
            let bg_id = ui.make_id("files_breadcrumb_bg");
            let mut seg_x = loc_rect.x + 6.0;
            let mut nav_target: Option<String> = None;

            if self.in_trash {
                let pill_r = RectF::new(seg_x, loc_rect.y + 3.0, 74.0, loc_rect.h - 6.0);
                ui.painter().icon(
                    "delete",
                    RectF::new(pill_r.x + 4.0, pill_r.y + 4.0, 16.0, 16.0),
                    colors.accent,
                );
                let mut st = fonts.strong;
                st.color = colors.text.premultiplied();
                ui.painter()
                    .text(Point::new(pill_r.x + 24.0, pill_r.y + 4.0), "Trash", st);
                seg_x = pill_r.right() + 4.0;
            } else {
                let crumbs = model::split_breadcrumbs(&self.current_dir);
                let total = crumbs.len();
                let start_idx = total.saturating_sub(5);
                for (i, (label, full)) in crumbs.iter().enumerate().skip(start_idx) {
                    let is_last = i + 1 == total;
                    let mut st = if is_last { fonts.strong } else { fonts.body };
                    st.color = if is_last {
                        colors.text.premultiplied()
                    } else {
                        colors.text2.premultiplied()
                    };
                    let text_w = ui.measure_text(label, st).w.min(130.0);
                    let pill_w = text_w + 14.0;
                    if seg_x + pill_w > loc_rect.right() - 8.0 {
                        break;
                    }
                    let pill_r = RectF::new(seg_x, loc_rect.y + 3.0, pill_w, loc_rect.h - 6.0);
                    let pid = ui.make_id(("files_crumb", full.as_str()));
                    let resp = ui.interact(pid, pill_r, true);
                    ui.record_widget(pid, "breadcrumb", label.clone(), pill_r);

                    // Register breadcrumb segment as drag-and-drop target.
                    self.drop_target_rects.push((full.clone(), pill_r, false));
                    let is_drop_hot = self.hover_drop_target.as_deref() == Some(full.as_str());

                    if is_drop_hot {
                        ui.painter().fill_round_rect(
                            pill_r,
                            metrics.radius_small,
                            colors.selection,
                        );
                    } else if resp.hovered {
                        ui.set_pointer(PointerShape::Hand);
                        ui.painter()
                            .fill_round_rect(pill_r, metrics.radius_small, colors.hover);
                    }
                    ui.painter().text_layout(
                        Point::new(pill_r.x + 7.0, pill_r.y + 4.0),
                        label,
                        st,
                        &LayoutOptions {
                            max_width: Some(text_w + 2.0),
                            wrap: Wrap::None,
                            align: Align::Left,
                            ellipsis: Ellipsis::End,
                            max_lines: Some(1),
                            ..LayoutOptions::default()
                        },
                    );
                    if resp.clicked && !is_last {
                        nav_target = Some(full.clone());
                    }
                    seg_x = pill_r.right() + 2.0;
                    if !is_last && label != "/" && seg_x + 12.0 < loc_rect.right() - 4.0 {
                        let mut sep_st = fonts.caption;
                        sep_st.color = colors.text3.premultiplied();
                        ui.painter()
                            .text(Point::new(seg_x + 1.0, loc_rect.y + 8.0), "/", sep_st);
                        seg_x += 10.0;
                    }
                }
            }

            // Clicking trailing empty space in the breadcrumb bar switches to path editing.
            let empty_w = (loc_rect.right() - seg_x - 2.0).max(0.0);
            if empty_w >= 12.0 {
                let empty_r = RectF::new(seg_x, loc_rect.y, empty_w, loc_rect.h);
                let empty_resp = ui.interact(bg_id, empty_r, false);
                ui.record_widget(bg_id, "button", "Edit location", empty_r);
                if empty_resp.hovered {
                    ui.set_pointer(PointerShape::Text);
                }
                if empty_resp.clicked {
                    self.location_editing = true;
                    self.location_text = self.current_dir.clone();
                    self.location_focus_requested = true;
                }
            }

            if let Some(target) = nav_target {
                self.navigate_to(&target);
            }
        }

        // Search field.
        let search_rect = RectF::new(right_start, btn_y, search_w, btn_sz);
        let prev_query = self.search_query.clone();
        ui.with_rect(search_rect, StackLayout::row(0.0), |ui| {
            let sid = ui.make_id(("text_field", "search"));
            if self.search_focus_requested {
                ui.request_focus(sid);
                self.search_focus_requested = false;
            }
            let resp = ui.search_field(&mut self.search_query, "Search folder...");
            self.search_field_id = Some(resp.id);
        });
        if self.search_query != prev_query {
            self.start_background_search();
        }

        // Right toolbar buttons: List, Icons, Hidden, New Folder, More.
        let mut bx = search_rect.right() + 8.0;
        let tool_specs = [
            (
                "files_view_list",
                "list",
                "List view",
                self.config.view_mode == ViewMode::List,
                true,
            ),
            (
                "files_view_icons",
                "grid",
                "Icon view",
                self.config.view_mode == ViewMode::Icons,
                true,
            ),
            (
                "files_hidden",
                if self.config.show_hidden {
                    "eye"
                } else {
                    "eye-off"
                },
                "Show hidden files",
                self.config.show_hidden,
                true,
            ),
            (
                "files_new_folder",
                "folder-new",
                "New Folder",
                false,
                !self.in_trash,
            ),
            (
                "files_more",
                "more",
                "More actions",
                self.more_menu_open,
                true,
            ),
        ];

        let mut more_anchor = RectF::new(0.0, 0.0, 0.0, 0.0);
        for (idx, (id_key, icon, tip, active, enabled)) in tool_specs.iter().enumerate() {
            let r = RectF::new(bx, btn_y, btn_sz, btn_sz);
            if idx == 4 {
                more_anchor = r;
            }
            let id = ui.make_id(*id_key);
            let resp = if *enabled {
                ui.interact(id, r, true)
            } else {
                fe_ui::Response::default()
            };
            ui.record_widget(id, "icon_button", *tip, r);
            if *active {
                ui.painter()
                    .fill_round_rect(r, metrics.radius_small, colors.selection);
            } else if resp.hovered && *enabled {
                ui.set_pointer(PointerShape::Hand);
                ui.painter()
                    .fill_round_rect(r, metrics.radius_small, colors.hover);
            }
            let ic = if !*enabled {
                colors.text3
            } else if *active {
                colors.accent
            } else {
                colors.text
            };
            ui.painter()
                .icon(*icon, RectF::new(r.x + 7.0, r.y + 7.0, 16.0, 16.0), ic);

            if resp.clicked && *enabled {
                match idx {
                    0 => self.set_view_mode(ViewMode::List),
                    1 => self.set_view_mode(ViewMode::Icons),
                    2 => self.toggle_hidden(),
                    3 => self.open_create_dialog(CreateKind::Folder),
                    4 => self.more_menu_open = !self.more_menu_open,
                    _ => {}
                }
            }
            bx += btn_sz + 3.0;
        }

        if self.more_menu_open {
            let mut items = Vec::new();
            if self.in_trash {
                items.push(MenuItem::new("Empty Trash"));
                items.push(MenuItem::new("Refresh").shortcut("F5"));
            } else {
                items.push(MenuItem::new("New Folder").shortcut("Ctrl+Shift+N"));
                items.push(MenuItem::new("New File"));
                items.push(MenuItem::separator());
                items.push(
                    MenuItem::new(if self.config.show_hidden {
                        "Hide Hidden Files"
                    } else {
                        "Show Hidden Files"
                    })
                    .shortcut("Ctrl+H"),
                );
                items.push(MenuItem::new("Folder Properties").shortcut("Alt+Enter"));
            }
            let pid = ui.make_id("files_more_popup");
            if let Some(choice) =
                ui.context_menu_at(pid, more_anchor, &mut self.more_menu_open, &items)
            {
                let label = items[choice].label.as_str();
                match label {
                    "New Folder" => self.open_create_dialog(CreateKind::Folder),
                    "New File" => self.open_create_dialog(CreateKind::File),
                    "Show Hidden Files" | "Hide Hidden Files" => self.toggle_hidden(),
                    "Folder Properties" => {
                        let cur = self.current_dir.clone();
                        self.open_properties_for(&cur);
                    }
                    "Empty Trash" => self.request_empty_trash(),
                    "Refresh" => {
                        self.reload_current_dir();
                        self.refresh_places();
                    }
                    _ => {}
                }
            }
        }
    }

    fn draw_sidebar(&mut self, ui: &mut Ui<'_>, rect: RectF) {
        let colors = *ui.colors();
        let metrics = *ui.metrics();
        let fonts = *ui.fonts();

        ui.painter().fill_rect(rect, colors.surface2);
        ui.painter()
            .vline(rect.right() - 1.0, rect.y, rect.h, colors.line);

        let places_clone = self.places.clone();
        let mut navigate_target: Option<(String, bool)> = None;
        let mut y = rect.y + 8.0;
        let inner_x = rect.x + 8.0;
        let inner_w = (rect.w - 16.0).max(80.0);

        let draw_section_header = |ui: &mut Ui<'_>, y: &mut f32, title: &str| {
            let mut st = fonts.caption;
            st.color = colors.text3.premultiplied();
            ui.painter()
                .text(Point::new(inner_x + 6.0, *y + 2.0), title, st);
            *y += 20.0;
        };

        // Places section (Home, Desktop, Documents, Downloads, Pictures, Music, Videos).
        draw_section_header(ui, &mut y, "PLACES");
        for pl in places_clone
            .iter()
            .filter(|p| !matches!(p.kind, PlaceKind::Disk | PlaceKind::Trash))
        {
            if y + 28.0 > rect.bottom() - 8.0 {
                break;
            }
            let row_r = RectF::new(inner_x, y, inner_w, 28.0);
            let active = !self.in_trash && self.current_dir == pl.path;
            let id = ui.make_id(("files_place", pl.label.as_str()));
            let resp = ui.interact(id, row_r, true);
            ui.record_widget(id, "sidebar_item", pl.label.clone(), row_r);

            self.drop_target_rects.push((pl.path.clone(), row_r, false));
            let drop_hot = self.hover_drop_target.as_deref() == Some(pl.path.as_str());

            if drop_hot || active {
                ui.painter()
                    .fill_round_rect(row_r, metrics.radius_small, colors.selection);
            } else if resp.hovered {
                ui.set_pointer(PointerShape::Hand);
                ui.painter()
                    .fill_round_rect(row_r, metrics.radius_small, colors.hover);
            }
            let ic = if active || drop_hot {
                colors.accent
            } else {
                colors.text2
            };
            ui.painter().icon(
                pl.icon,
                RectF::new(row_r.x + 8.0, row_r.y + 6.0, 16.0, 16.0),
                ic,
            );
            let mut st = if active { fonts.strong } else { fonts.body };
            st.color = colors.text.premultiplied();
            ui.painter().text_layout(
                Point::new(row_r.x + 30.0, row_r.y + 6.0),
                &pl.label,
                st,
                &LayoutOptions {
                    max_width: Some(row_r.w - 36.0),
                    wrap: Wrap::None,
                    align: Align::Left,
                    ellipsis: Ellipsis::End,
                    max_lines: Some(1),
                    ..LayoutOptions::default()
                },
            );
            if resp.clicked {
                navigate_target = Some((pl.path.clone(), false));
            }
            y += 30.0;
        }

        // Disks section with free-space bar meters.
        y += 8.0;
        draw_section_header(ui, &mut y, "DISKS");
        for pl in places_clone.iter().filter(|p| p.kind == PlaceKind::Disk) {
            let row_h = if pl.total_bytes.is_some() { 44.0 } else { 28.0 };
            if y + row_h > rect.bottom() - 44.0 {
                break;
            }
            let row_r = RectF::new(inner_x, y, inner_w, row_h);
            let active = !self.in_trash && self.current_dir == pl.path;
            let id = ui.make_id(("files_disk", pl.path.as_str()));
            let resp = ui.interact(id, row_r, true);
            ui.record_widget(id, "sidebar_item", pl.label.clone(), row_r);

            self.drop_target_rects.push((pl.path.clone(), row_r, false));
            let drop_hot = self.hover_drop_target.as_deref() == Some(pl.path.as_str());

            if drop_hot || active {
                ui.painter()
                    .fill_round_rect(row_r, metrics.radius_small, colors.selection);
            } else if resp.hovered {
                ui.set_pointer(PointerShape::Hand);
                ui.painter()
                    .fill_round_rect(row_r, metrics.radius_small, colors.hover);
            }
            let ic = if active || drop_hot {
                colors.accent
            } else {
                colors.text2
            };
            ui.painter().icon(
                pl.icon,
                RectF::new(row_r.x + 8.0, row_r.y + 6.0, 16.0, 16.0),
                ic,
            );
            let mut st = if active { fonts.strong } else { fonts.body };
            st.color = colors.text.premultiplied();
            ui.painter().text_layout(
                Point::new(row_r.x + 30.0, row_r.y + 5.0),
                &pl.label,
                st,
                &LayoutOptions {
                    max_width: Some(row_r.w - 36.0),
                    wrap: Wrap::None,
                    align: Align::Left,
                    ellipsis: Ellipsis::End,
                    max_lines: Some(1),
                    ..LayoutOptions::default()
                },
            );

            if let (Some(free), Some(total)) = (pl.free_bytes, pl.total_bytes) {
                let used = total.saturating_sub(free);
                let frac = if total > 0 {
                    (used as f64 / total as f64).clamp(0.0, 1.0) as f32
                } else {
                    0.0
                };
                let bar_r = RectF::new(
                    row_r.x + 30.0,
                    row_r.y + 24.0,
                    (row_r.w - 40.0).max(20.0),
                    4.0,
                );
                ui.painter().fill_round_rect(bar_r, 2.0, colors.line);
                let fill_color = if frac > 0.90 {
                    colors.danger
                } else if frac > 0.75 {
                    colors.warn
                } else {
                    colors.accent
                };
                ui.painter().fill_round_rect(
                    RectF::new(bar_r.x, bar_r.y, (bar_r.w * frac).max(2.0), bar_r.h),
                    2.0,
                    fill_color,
                );
                let mut cap = fonts.caption;
                cap.color = colors.text3.premultiplied();
                let free_str = format!("{} free", model::format_size(free));
                ui.painter()
                    .text(Point::new(row_r.x + 30.0, row_r.y + 30.0), free_str, cap);
            }

            if resp.clicked {
                navigate_target = Some((pl.path.clone(), false));
            }
            y += row_h + 2.0;
        }

        // Trash pinned near bottom of sidebar.
        let trash_y = (rect.bottom() - 38.0).max(y + 8.0);
        if trash_y + 30.0 <= rect.bottom() {
            ui.painter()
                .hline(inner_x, trash_y - 6.0, inner_w, colors.line);
            let row_r = RectF::new(inner_x, trash_y, inner_w, 30.0);
            let active = self.in_trash;
            let id = ui.make_id("files_place_trash");
            let resp = ui.interact(id, row_r, true);
            ui.record_widget(id, "sidebar_item", "Trash", row_r);

            self.drop_target_rects
                .push((self.trash_root.clone(), row_r, true));
            let drop_hot = self.hover_drop_target.as_deref() == Some(self.trash_root.as_str());

            if drop_hot || active {
                ui.painter()
                    .fill_round_rect(row_r, metrics.radius_small, colors.selection);
            } else if resp.hovered {
                ui.set_pointer(PointerShape::Hand);
                ui.painter()
                    .fill_round_rect(row_r, metrics.radius_small, colors.hover);
            }
            let ic = if active || drop_hot {
                colors.accent
            } else {
                colors.text2
            };
            ui.painter().icon(
                "delete",
                RectF::new(row_r.x + 8.0, row_r.y + 7.0, 16.0, 16.0),
                ic,
            );
            let label = if self.trash_count > 0 {
                format!("Trash ({})", self.trash_count)
            } else {
                String::from("Trash")
            };
            let mut st = if active { fonts.strong } else { fonts.body };
            st.color = colors.text.premultiplied();
            ui.painter()
                .text(Point::new(row_r.x + 30.0, row_r.y + 7.0), label, st);
            if resp.clicked {
                navigate_target = Some((self.trash_root.clone(), true));
            }
        }

        // Sidebar right-edge resize handle.
        let handle_r = RectF::new(rect.right() - 4.0, rect.y, 6.0, rect.h);
        let handle_id = ui.make_id("files_sidebar_split");
        let handle_resp = ui.interact(handle_id, handle_r, false);
        if handle_resp.hovered || self.sidebar_dragging {
            ui.set_pointer(PointerShape::Hand);
        }
        let ptr = ui.input().pointer;
        if !self.sidebar_dragging
            && handle_resp.hovered
            && ptr.just_pressed == Some(PointerButton::Primary)
            && let Some(pos) = ptr.pos
        {
            self.sidebar_dragging = true;
            self.sidebar_drag_start_x = pos.x;
            self.sidebar_drag_start_w = self.config.sidebar_width;
        }
        if self.sidebar_dragging {
            if ptr.primary_down {
                if let Some(pos) = ptr.pos {
                    let nw = (self.sidebar_drag_start_w + (pos.x - self.sidebar_drag_start_x))
                        .clamp(150.0, 320.0);
                    self.config.sidebar_width = nw;
                }
            } else {
                self.sidebar_dragging = false;
                self.save_config();
            }
        }

        if let Some((path, is_trash)) = navigate_target {
            if is_trash {
                self.open_trash();
            } else {
                self.navigate_to(&path);
            }
        }
    }

    fn draw_main_pane(&mut self, ui: &mut Ui<'_>, rect: RectF) {
        let colors = *ui.colors();
        let metrics = *ui.metrics();
        let fonts = *ui.fonts();

        ui.painter().fill_rect(rect, colors.surface);
        let mut y = rect.y;

        // Trash action header bar when viewing Trash.
        if self.in_trash {
            let bar_r = RectF::new(rect.x, y, rect.w, 36.0);
            ui.painter().fill_rect(bar_r, colors.surface2);
            ui.painter()
                .hline(bar_r.x, bar_r.bottom() - 1.0, bar_r.w, colors.line);
            let mut st = fonts.body;
            st.color = colors.text2.premultiplied();
            let info = if self.entries.is_empty() {
                String::from("Trash is empty.")
            } else {
                format!(
                    "{} {} in Trash. Select items to restore or remove permanently.",
                    self.entries.len(),
                    if self.entries.len() == 1 {
                        "item"
                    } else {
                        "items"
                    }
                )
            };
            ui.painter()
                .text(Point::new(bar_r.x + 12.0, bar_r.y + 10.0), info, st);

            let btn_area = RectF::new(bar_r.right() - 220.0, bar_r.y + 4.0, 212.0, 28.0);
            let mut restore_clicked = false;
            let mut empty_clicked = false;
            let has_sel = !self.selected_paths.is_empty();
            let has_any = !self.entries.is_empty();
            ui.with_rect(btn_area, StackLayout::row(6.0), |ui| {
                ui.with_disabled(!has_sel, |ui| {
                    if ui.button("Restore").clicked {
                        restore_clicked = true;
                    }
                });
                ui.with_disabled(!has_any, |ui| {
                    if ui.danger_button("Empty Trash").clicked {
                        empty_clicked = true;
                    }
                });
            });
            if restore_clicked {
                self.restore_selected_from_trash();
            }
            if empty_clicked {
                self.request_empty_trash();
            }
            y += 36.0;
        }

        // Search summary strip when searching below current folder.
        if !self.search_query.trim().is_empty() && !self.in_trash {
            let bar_r = RectF::new(rect.x, y, rect.w, 30.0);
            ui.painter().fill_rect(bar_r, colors.surface2);
            ui.painter()
                .hline(bar_r.x, bar_r.bottom() - 1.0, bar_r.w, colors.line);
            let mut st = fonts.caption;
            st.color = colors.text2.premultiplied();
            let label = if self.search_running {
                format!(
                    "Searching below {}... {} matches so far",
                    self.current_dir,
                    self.entries.len()
                )
            } else if self.search_truncated {
                format!(
                    "Showing first {} matches below {} (refine search to narrow)",
                    self.entries.len(),
                    self.current_dir
                )
            } else {
                format!(
                    "{} {} below {}",
                    self.entries.len(),
                    if self.entries.len() == 1 {
                        "match"
                    } else {
                        "matches"
                    },
                    self.current_dir
                )
            };
            ui.painter()
                .text(Point::new(bar_r.x + 12.0, bar_r.y + 8.0), label, st);
            y += 30.0;
        }

        // Active inline rename strip (if renaming an item).
        if self.inline_rename.is_some() {
            let ren_r = RectF::new(rect.x, y, rect.w, 38.0);
            ui.painter().fill_rect(ren_r, colors.surface2);
            ui.painter()
                .hline(ren_r.x, ren_r.bottom() - 1.0, ren_r.w, colors.line);

            let mut commit = false;
            let mut cancel = false;
            if let Some(ref mut ren) = self.inline_rename {
                let mut st = fonts.strong;
                st.color = colors.text.premultiplied();
                ui.painter()
                    .text(Point::new(ren_r.x + 12.0, ren_r.y + 11.0), "Rename:", st);

                let input_r = RectF::new(
                    ren_r.x + 76.0,
                    ren_r.y + 4.0,
                    (ren_r.w - 230.0).max(140.0),
                    30.0,
                );
                ui.with_rect(input_r, StackLayout::row(0.0), |ui| {
                    let rid = ui.make_id(("text_field", "New name"));
                    if ren.focus_requested {
                        ui.request_focus(rid);
                        ren.focus_requested = false;
                    }
                    let resp = ui.text_field("New name", &mut ren.draft);
                    if resp.focused
                        && (ui.input().key_pressed(KEY_ENTER)
                            || ui.input().key_pressed(KEY_KPENTER))
                    {
                        commit = true;
                    }
                });

                let btns_r = RectF::new(ren_r.right() - 146.0, ren_r.y + 4.0, 138.0, 30.0);
                ui.with_rect(btns_r, StackLayout::row(6.0), |ui| {
                    if ui.primary_button("Apply").clicked {
                        commit = true;
                    }
                    if ui.button("Cancel").clicked {
                        cancel = true;
                    }
                });
            }
            if commit {
                self.commit_inline_rename();
            } else if cancel {
                self.inline_rename = None;
            }
            y += 38.0;
        }

        // Error state (cannot read folder).
        if let Some(err) = self.load_error.clone() {
            let err_area = RectF::new(rect.x, y, rect.w, (rect.bottom() - y).max(80.0));
            self.last_viewport_rect = err_area;
            ui.with_rect(
                RectF::new(
                    err_area.x + 40.0,
                    err_area.y + 48.0,
                    (err_area.w - 80.0).max(200.0),
                    156.0,
                ),
                StackLayout::column(8.0),
                |ui| {
                    ui.empty_state("error", "Cannot open this folder", &err);
                },
            );
            let btn_w = 112.0;
            let btn_x = err_area.x + ((err_area.w - btn_w) * 0.5).max(0.0);
            ui.with_rect(
                RectF::new(btn_x, err_area.y + 212.0, btn_w, 36.0),
                StackLayout::column(0.0),
                |ui| {
                    if ui.primary_button("Go Up").clicked {
                        self.go_up();
                    }
                },
            );
            return;
        }

        // Empty state (folder / search / trash has zero entries).
        if self.entries.is_empty() {
            let empty_area = RectF::new(rect.x, y, rect.w, (rect.bottom() - y).max(80.0));
            self.last_viewport_rect = empty_area;
            self.handle_empty_area_context_menu(ui, empty_area);
            let (icon, title, detail) = if !self.search_query.trim().is_empty() {
                if self.search_running {
                    (
                        "search",
                        "Searching...",
                        "Looking through subfolders for matching names.",
                    )
                } else {
                    (
                        "search",
                        "No matching files",
                        "Try a shorter name or clear the search box.",
                    )
                }
            } else if self.in_trash {
                (
                    "delete",
                    "Trash is empty",
                    "Items you delete will appear here until you empty Trash.",
                )
            } else if !self.config.show_hidden {
                (
                    "folder-open",
                    "This folder is empty",
                    "Create a new folder, paste files, or press Ctrl+H to show hidden files.",
                )
            } else {
                (
                    "folder-open",
                    "This folder is empty",
                    "Create a new folder or paste items here.",
                )
            };
            ui.with_rect(
                RectF::new(
                    empty_area.x + 40.0,
                    empty_area.y + ((empty_area.h - 150.0) * 0.4).max(24.0),
                    (empty_area.w - 80.0).max(200.0),
                    160.0,
                ),
                StackLayout::column(8.0),
                |ui| {
                    ui.empty_state(icon, title, detail);
                },
            );
            return;
        }

        // Non-empty view: List view or Icon view.
        match self.config.view_mode {
            ViewMode::List => {
                let header_r = RectF::new(rect.x, y, rect.w, TABLE_HEADER_HEIGHT);
                let col_widths = compute_list_columns(rect.w);
                let order = if self.config.sort_ascending {
                    SortOrder::Ascending
                } else {
                    SortOrder::Descending
                };
                let cols = [
                    TableColumn {
                        title: "Name",
                        width: col_widths[0],
                        sortable: true,
                        resizable: false,
                    },
                    TableColumn {
                        title: "Size",
                        width: col_widths[1],
                        sortable: true,
                        resizable: false,
                    },
                    TableColumn {
                        title: "Type",
                        width: col_widths[2],
                        sortable: true,
                        resizable: false,
                    },
                    TableColumn {
                        title: "Modified",
                        width: col_widths[3],
                        sortable: true,
                        resizable: false,
                    },
                ];
                let mut clicked_col = None;
                ui.with_rect(header_r, StackLayout::column(0.0), |ui| {
                    clicked_col =
                        ui.table_header(&cols, Some(self.config.sort_column.index()), order);
                });
                if let Some(cidx) = clicked_col
                    && let Some(sc) = SortColumn::from_index(cidx)
                {
                    self.click_sort_column(sc);
                }
                y += TABLE_HEADER_HEIGHT;

                let vp = RectF::new(rect.x, y, rect.w, (rect.bottom() - y).max(40.0));
                self.last_viewport_rect = vp;
                self.draw_list_rows(ui, vp, col_widths);
            }
            ViewMode::Icons => {
                let vp = RectF::new(rect.x, y, rect.w, (rect.bottom() - y).max(40.0));
                self.last_viewport_rect = vp;
                self.draw_icon_grid(ui, vp);
            }
        }

        // Rubber-band and internal drag-and-drop handling over the viewport.
        self.update_pointer_drag_and_rubber_band(ui, metrics);
    }

    fn draw_list_rows(&mut self, ui: &mut Ui<'_>, vp: RectF, col_widths: [f32; 4]) {
        let colors = *ui.colors();
        let fonts = *ui.fonts();
        let count = self.entries.len();
        let list_id = ui.make_id(("files_list", self.current_dir.as_str(), self.in_trash));

        let mut clicked_item: Option<(usize, Modifiers, u8)> = None;
        let mut right_clicked_item: Option<(usize, Point)> = None;
        let mut pressed_item: Option<(usize, Point)> = None;
        let mut visible_rects: Vec<(usize, RectF)> = Vec::new();
        let mut folder_drops: Vec<(String, RectF, bool)> = Vec::new();

        let entries_ptr = &self.entries;
        let selected_ref = &self.selected_set;
        let hover_drop_ref = self.hover_drop_target.as_deref();
        let in_trash = self.in_trash;
        let is_search = !self.search_query.trim().is_empty();
        let cut_set: BTreeSet<&str> = match &self.clipboard {
            Some(c) if c.mode == ClipboardMode::Cut => c.paths.iter().map(String::as_str).collect(),
            _ => BTreeSet::new(),
        };

        ui.with_rect(vp, StackLayout::column(0.0), |ui| {
            let _range =
                ui.virtual_list(list_id, count, LIST_ROW_HEIGHT, vp.h, |ui, idx, row_r| {
                    let ent = &entries_ptr[idx];
                    let selected = selected_ref.contains(&ent.path);
                    let is_cut = !cut_set.is_empty() && cut_set.contains(ent.path.as_str());
                    let drop_hot = ent.is_dir && hover_drop_ref == Some(ent.path.as_str());

                    let id = ui.make_id(("files_row", idx));
                    let resp = ui.interact(id, row_r, true);
                    ui.record_widget(id, "list_item", ent.name.clone(), row_r);
                    visible_rects.push((idx, row_r));
                    if ent.is_dir && !in_trash {
                        folder_drops.push((ent.path.clone(), row_r, false));
                    }

                    // Zebra striping + selection + drop target highlight.
                    let bg = if drop_hot || selected {
                        colors.selection
                    } else if resp.hovered {
                        colors.hover
                    } else if idx % 2 == 1 {
                        colors.surface2.with_alpha(96)
                    } else {
                        Color::TRANSPARENT
                    };
                    if bg.a > 0 {
                        ui.painter().fill_rect(row_r, bg);
                    }
                    if drop_hot {
                        ui.painter().stroke_rect(row_r, 1.5, colors.accent);
                    }

                    // Icon + name column.
                    let mut cx = row_r.x;
                    let icon_color = if ent.is_broken_symlink {
                        colors.danger
                    } else if is_cut {
                        colors.text3
                    } else if ent.is_dir {
                        colors.accent
                    } else {
                        colors.text2
                    };
                    ui.painter().icon(
                        ent.icon_name,
                        RectF::new(cx + 10.0, row_r.y + 7.0, 16.0, 16.0),
                        icon_color,
                    );

                    let mut name_st = if ent.is_dir { fonts.strong } else { fonts.body };
                    name_st.color = if ent.is_broken_symlink {
                        colors.danger.premultiplied()
                    } else if is_cut || ent.is_hidden {
                        colors.text2.premultiplied()
                    } else {
                        colors.text.premultiplied()
                    };

                    let display_name = if is_search && let Some(ref rel) = ent.relative_dir {
                        format!("{}  ({})", ent.name, rel)
                    } else if in_trash
                        && let Some(ref ti) = ent.trash_info
                        && let Some(ref orig) = ti.original_path
                    {
                        format!("{}  [{}]", ent.name, orig)
                    } else {
                        ent.name.clone()
                    };
                    ui.painter().text_layout(
                        Point::new(cx + 32.0, row_r.y + 6.0),
                        &display_name,
                        name_st,
                        &LayoutOptions {
                            max_width: Some((col_widths[0] - 38.0).max(40.0)),
                            wrap: Wrap::None,
                            align: Align::Left,
                            ellipsis: Ellipsis::End,
                            max_lines: Some(1),
                            ..LayoutOptions::default()
                        },
                    );
                    cx += col_widths[0];

                    // Size column.
                    let mut meta_st = fonts.body;
                    meta_st.color = colors.text2.premultiplied();
                    let size_txt = if ent.is_dir {
                        String::from("-")
                    } else {
                        model::format_size(ent.size)
                    };
                    ui.painter().text_layout(
                        Point::new(cx + 6.0, row_r.y + 6.0),
                        &size_txt,
                        meta_st,
                        &LayoutOptions {
                            max_width: Some((col_widths[1] - 12.0).max(20.0)),
                            wrap: Wrap::None,
                            align: Align::Right,
                            ellipsis: Ellipsis::End,
                            max_lines: Some(1),
                            ..LayoutOptions::default()
                        },
                    );
                    cx += col_widths[1];

                    // Type column.
                    ui.painter().text_layout(
                        Point::new(cx + 8.0, row_r.y + 6.0),
                        ent.type_label,
                        meta_st,
                        &LayoutOptions {
                            max_width: Some((col_widths[2] - 12.0).max(20.0)),
                            wrap: Wrap::None,
                            align: Align::Left,
                            ellipsis: Ellipsis::End,
                            max_lines: Some(1),
                            ..LayoutOptions::default()
                        },
                    );
                    cx += col_widths[2];

                    // Modified column.
                    let time_txt = if in_trash
                        && let Some(ref ti) = ent.trash_info
                        && let Some(ref d) = ti.deletion_date
                    {
                        d.replace('T', " ")
                    } else {
                        model::format_time_short(ent.modified_secs)
                    };
                    ui.painter().text_layout(
                        Point::new(cx + 8.0, row_r.y + 6.0),
                        &time_txt,
                        meta_st,
                        &LayoutOptions {
                            max_width: Some((col_widths[3] - 14.0).max(20.0)),
                            wrap: Wrap::None,
                            align: Align::Left,
                            ellipsis: Ellipsis::End,
                            max_lines: Some(1),
                            ..LayoutOptions::default()
                        },
                    );

                    // Pointer events on row.
                    let ptr = ui.input().pointer;
                    if resp.hovered {
                        ui.set_pointer(PointerShape::Hand);
                    }
                    if resp.hovered
                        && ptr.just_pressed == Some(PointerButton::Primary)
                        && let Some(pos) = ptr.pos
                    {
                        pressed_item = Some((idx, pos));
                    }
                    if resp.clicked {
                        let clicks = if resp.double_clicked { 2 } else { 1 };
                        clicked_item = Some((idx, ui.input().modifiers, clicks));
                    }
                    if resp.hovered
                        && ptr.just_pressed == Some(PointerButton::Secondary)
                        && let Some(pos) = ptr.pos
                    {
                        right_clicked_item = Some((idx, pos));
                    }
                });
        });

        self.visible_item_rects = visible_rects;
        self.drop_target_rects.extend(folder_drops);
        self.apply_item_pointer_actions(ui, vp, pressed_item, clicked_item, right_clicked_item);
    }

    fn draw_icon_grid(&mut self, ui: &mut Ui<'_>, vp: RectF) {
        let colors = *ui.colors();
        let metrics = *ui.metrics();
        let fonts = *ui.fonts();

        let pad = 10.0;
        let avail_w = (vp.w - pad * 2.0 - 12.0).max(ICON_CELL_W);
        let cols = (((avail_w + ICON_GRID_GAP) / (ICON_CELL_W + ICON_GRID_GAP)) as usize).max(1);
        self.last_icon_cols = cols;
        let row_count = self.entries.len().div_ceil(cols);
        let grid_id = ui.make_id(("files_grid", self.current_dir.as_str(), self.in_trash));

        let mut clicked_item: Option<(usize, Modifiers, u8)> = None;
        let mut right_clicked_item: Option<(usize, Point)> = None;
        let mut pressed_item: Option<(usize, Point)> = None;
        let mut visible_rects: Vec<(usize, RectF)> = Vec::new();
        let mut folder_drops: Vec<(String, RectF, bool)> = Vec::new();

        let entries_ptr = &self.entries;
        let selected_ref = &self.selected_set;
        let hover_drop_ref = self.hover_drop_target.as_deref();
        let in_trash = self.in_trash;
        let thumbs = &self.thumbs;
        let cut_set: BTreeSet<&str> = match &self.clipboard {
            Some(c) if c.mode == ClipboardMode::Cut => c.paths.iter().map(String::as_str).collect(),
            _ => BTreeSet::new(),
        };

        ui.with_rect(vp, StackLayout::column(0.0), |ui| {
            let _range = ui.virtual_list(
                grid_id,
                row_count,
                ICON_ROW_HEIGHT,
                vp.h,
                |ui, row_idx, row_r| {
                    for c in 0..cols {
                        let idx = row_idx * cols + c;
                        if idx >= entries_ptr.len() {
                            break;
                        }
                        let ent = &entries_ptr[idx];
                        let card_x = row_r.x + pad + c as f32 * (ICON_CELL_W + ICON_GRID_GAP);
                        let card_r = RectF::new(card_x, row_r.y + 4.0, ICON_CELL_W, ICON_CELL_H);
                        let selected = selected_ref.contains(&ent.path);
                        let is_cut = !cut_set.is_empty() && cut_set.contains(ent.path.as_str());
                        let drop_hot = ent.is_dir && hover_drop_ref == Some(ent.path.as_str());

                        let id = ui.make_id(("files_card", idx));
                        let resp = ui.interact(id, card_r, true);
                        ui.record_widget(id, "icon_item", ent.name.clone(), card_r);
                        visible_rects.push((idx, card_r));
                        if ent.is_dir && !in_trash {
                            folder_drops.push((ent.path.clone(), card_r, false));
                        }

                        if drop_hot || selected {
                            ui.painter().fill_round_rect(
                                card_r,
                                metrics.radius_control,
                                colors.selection,
                            );
                            ui.painter().stroke_round_rect(
                                card_r,
                                metrics.radius_control,
                                1.5,
                                colors.accent,
                            );
                        } else if resp.hovered {
                            ui.painter().fill_round_rect(
                                card_r,
                                metrics.radius_control,
                                colors.hover,
                            );
                        }

                        // Thumbnail or vector icon centered in top 64px area.
                        let thumb_box = RectF::new(
                            card_r.x + (card_r.w - 64.0) * 0.5,
                            card_r.y + 6.0,
                            64.0,
                            60.0,
                        );
                        let mut drew_thumb = false;
                        if ent.is_image
                            && let Some(img) = thumbs.get_or_request(
                                &ent.path,
                                ent.modified_secs,
                                ent.size,
                                THUMB_BOX_EDGE,
                            )
                        {
                            let iw = img.width.max(1) as f32;
                            let ih = img.height.max(1) as f32;
                            let scale = (thumb_box.w / iw).min(thumb_box.h / ih).min(1.0);
                            let dw = (iw * scale).max(8.0);
                            let dh = (ih * scale).max(8.0);
                            let img_r = RectF::new(
                                thumb_box.x + (thumb_box.w - dw) * 0.5,
                                thumb_box.y + (thumb_box.h - dh) * 0.5,
                                dw,
                                dh,
                            );
                            ui.painter().image(img_r, &img);
                            ui.painter().stroke_rect(img_r, 1.0, colors.line);
                            drew_thumb = true;
                        }
                        if !drew_thumb {
                            let ic = if ent.is_broken_symlink {
                                colors.danger
                            } else if is_cut {
                                colors.text3
                            } else if ent.is_dir {
                                colors.accent
                            } else {
                                colors.text2
                            };
                            let ir = RectF::new(
                                card_r.x + (card_r.w - 38.0) * 0.5,
                                card_r.y + 16.0,
                                38.0,
                                38.0,
                            );
                            ui.painter().icon(ent.icon_name, ir, ic);
                        }

                        // Two-line centered label.
                        let mut st = fonts.caption;
                        st.color = if ent.is_broken_symlink {
                            colors.danger.premultiplied()
                        } else if is_cut || ent.is_hidden {
                            colors.text2.premultiplied()
                        } else {
                            colors.text.premultiplied()
                        };
                        ui.painter().text_layout(
                            Point::new(card_r.x + 6.0, card_r.y + 70.0),
                            &ent.name,
                            st,
                            &LayoutOptions {
                                max_width: Some(card_r.w - 12.0),
                                wrap: Wrap::Word,
                                align: Align::Center,
                                ellipsis: Ellipsis::End,
                                max_lines: Some(2),
                                ..LayoutOptions::default()
                            },
                        );

                        let ptr = ui.input().pointer;
                        if resp.hovered {
                            ui.set_pointer(PointerShape::Hand);
                        }
                        if resp.hovered
                            && ptr.just_pressed == Some(PointerButton::Primary)
                            && let Some(pos) = ptr.pos
                        {
                            pressed_item = Some((idx, pos));
                        }
                        if resp.clicked {
                            let clicks = if resp.double_clicked { 2 } else { 1 };
                            clicked_item = Some((idx, ui.input().modifiers, clicks));
                        }
                        if resp.hovered
                            && ptr.just_pressed == Some(PointerButton::Secondary)
                            && let Some(pos) = ptr.pos
                        {
                            right_clicked_item = Some((idx, pos));
                        }
                    }
                },
            );
        });

        self.visible_item_rects = visible_rects;
        self.drop_target_rects.extend(folder_drops);
        self.apply_item_pointer_actions(ui, vp, pressed_item, clicked_item, right_clicked_item);
    }

    fn apply_item_pointer_actions(
        &mut self,
        ui: &mut Ui<'_>,
        vp: RectF,
        pressed_item: Option<(usize, Point)>,
        clicked_item: Option<(usize, Modifiers, u8)>,
        right_clicked_item: Option<(usize, Point)>,
    ) {
        if self.has_blocking_modal() || self.context_menu.open || self.more_menu_open {
            return;
        }
        let ptr = ui.input().pointer;
        let mods = ui.input().modifiers;

        if let Some((idx, pos)) = pressed_item {
            let item_path = self.entries[idx].path.clone();
            if !self.is_selected(&item_path) && !mods.ctrl && !mods.shift {
                self.select_single(idx);
            }
            if !self.in_trash {
                let drag_paths = if self.is_selected(&item_path) {
                    self.selected_paths.clone()
                } else {
                    vec![item_path]
                };
                self.drag = DragMode::ArmedItem {
                    origin: pos,
                    paths: drag_paths,
                };
            }
        } else if ptr.just_pressed == Some(PointerButton::Primary)
            && let Some(pos) = ptr.pos
            && vp.contains(pos.x, pos.y)
            && !self
                .visible_item_rects
                .iter()
                .any(|(_, r)| r.contains(pos.x, pos.y))
        {
            if !mods.ctrl {
                self.clear_selection();
            }
            self.drag = DragMode::ArmedRubberBand {
                origin: pos,
                additive: mods.ctrl,
                base_selection: self.selected_paths.clone(),
            };
        }

        if let Some((idx, m, clicks)) = clicked_item {
            if clicks >= 2 {
                self.select_single(idx);
                self.activate_entry(idx);
            } else if m.shift {
                self.select_range(idx, m.ctrl);
            } else if m.ctrl {
                self.toggle_select(idx);
            } else {
                self.select_single(idx);
            }
        }

        if let Some((idx, pos)) = right_clicked_item {
            let p = self.entries[idx].path.clone();
            if !self.is_selected(&p) {
                self.select_single(idx);
            }
            self.context_menu = ContextMenuState {
                open: true,
                anchor: RectF::new(pos.x, pos.y, 1.0, 1.0),
                target_path: Some(p),
            };
        } else {
            self.handle_empty_area_context_menu(ui, vp);
        }
    }

    fn handle_empty_area_context_menu(&mut self, ui: &mut Ui<'_>, area: RectF) {
        if self.has_blocking_modal() || self.context_menu.open || self.more_menu_open {
            return;
        }
        let ptr = ui.input().pointer;
        if ptr.just_pressed == Some(PointerButton::Secondary)
            && let Some(pos) = ptr.pos
            && area.contains(pos.x, pos.y)
            && !self
                .visible_item_rects
                .iter()
                .any(|(_, r)| r.contains(pos.x, pos.y))
        {
            self.context_menu = ContextMenuState {
                open: true,
                anchor: RectF::new(pos.x, pos.y, 1.0, 1.0),
                target_path: None,
            };
        }
    }

    fn update_pointer_drag_and_rubber_band(&mut self, ui: &mut Ui<'_>, metrics: fe_theme::Metrics) {
        let ptr = ui.input().pointer;
        let mods = ui.input().modifiers;
        let colors = *ui.colors();
        let fonts = *ui.fonts();

        self.hover_drop_target = None;

        let current_drag = core::mem::replace(&mut self.drag, DragMode::None);
        match current_drag {
            DragMode::None => {}
            DragMode::ArmedItem { origin, paths } => {
                if ptr.primary_down
                    && let Some(pos) = ptr.pos
                {
                    let dx = pos.x - origin.x;
                    let dy = pos.y - origin.y;
                    if dx * dx + dy * dy >= DRAG_THRESHOLD * DRAG_THRESHOLD {
                        self.drag = DragMode::DraggingItems { paths, cursor: pos };
                    } else {
                        self.drag = DragMode::ArmedItem { origin, paths };
                    }
                }
            }
            DragMode::DraggingItems {
                paths, mut cursor, ..
            } => {
                if let Some(pos) = ptr.pos {
                    cursor = pos;
                }
                let copy_mode = mods.ctrl;
                // Find hovered drop target (last registered wins for overlay order).
                let mut found: Option<(String, bool)> = None;
                for (dest, r, is_trash) in &self.drop_target_rects {
                    if r.contains(cursor.x, cursor.y) {
                        // Do not allow dropping a folder into itself or its own descendant.
                        let valid = *is_trash
                            || !paths
                                .iter()
                                .any(|src| ops::is_same_or_descendant(src, dest));
                        if valid {
                            found = Some((dest.clone(), *is_trash));
                        }
                    }
                }
                if ptr.primary_down {
                    if let Some((ref dest, _)) = found {
                        self.hover_drop_target = Some(dest.clone());
                    }
                    // Paint subtle floating drag badge.
                    let verb = if found.as_ref().map(|(_, t)| *t).unwrap_or(false) {
                        "Move to Trash"
                    } else if copy_mode {
                        "Copy"
                    } else {
                        "Move"
                    };
                    let text = format!(
                        "{verb} {} {}",
                        paths.len(),
                        if paths.len() == 1 { "item" } else { "items" }
                    );
                    let mut st = fonts.strong;
                    st.color = colors.on_accent.premultiplied();
                    let tw = ui.measure_text(&text, st).w;
                    let badge_r = RectF::new(cursor.x + 14.0, cursor.y + 12.0, tw + 18.0, 26.0);
                    ui.painter()
                        .fill_round_rect(badge_r, metrics.radius_small, colors.accent);
                    ui.painter()
                        .text(Point::new(badge_r.x + 9.0, badge_r.y + 5.0), text, st);

                    self.drag = DragMode::DraggingItems { paths, cursor };
                } else if let Some((dest, is_trash)) = found {
                    self.execute_drop(paths, dest, is_trash, copy_mode);
                }
            }
            DragMode::ArmedRubberBand {
                origin,
                additive,
                base_selection,
            } => {
                if ptr.primary_down
                    && let Some(pos) = ptr.pos
                {
                    let dx = pos.x - origin.x;
                    let dy = pos.y - origin.y;
                    if dx * dx + dy * dy >= DRAG_THRESHOLD * DRAG_THRESHOLD {
                        self.drag = DragMode::RubberBand {
                            origin,
                            current: pos,
                            additive,
                            base_selection,
                        };
                    } else {
                        self.drag = DragMode::ArmedRubberBand {
                            origin,
                            additive,
                            base_selection,
                        };
                    }
                }
            }
            DragMode::RubberBand {
                origin,
                mut current,
                additive,
                base_selection,
            } => {
                if let Some(pos) = ptr.pos {
                    current = pos;
                }
                let x0 = origin.x.min(current.x);
                let y0 = origin.y.min(current.y);
                let x1 = origin.x.max(current.x);
                let y1 = origin.y.max(current.y);
                let band = RectF::new(x0, y0, (x1 - x0).max(1.0), (y1 - y0).max(1.0));

                let mut next_sel = if additive {
                    base_selection.clone()
                } else {
                    Vec::new()
                };
                let mut seen: BTreeSet<String> = next_sel.iter().cloned().collect();
                for (idx, item_r) in &self.visible_item_rects {
                    if rects_intersect(band, *item_r)
                        && let Some(ent) = self.entries.get(*idx)
                        && seen.insert(ent.path.clone())
                    {
                        next_sel.push(ent.path.clone());
                    }
                }
                self.selected_paths = next_sel;
                self.recompute_selection_cache();

                if ptr.primary_down {
                    ui.painter().fill_rect(band, colors.accent.with_alpha(48));
                    ui.painter().stroke_rect(band, 1.5, colors.accent);
                    self.drag = DragMode::RubberBand {
                        origin,
                        current,
                        additive,
                        base_selection,
                    };
                }
            }
        }
    }

    fn draw_banner_if_needed(&mut self, ui: &mut Ui<'_>, rect: RectF, op: &OpProgress) {
        let colors = *ui.colors();
        let fonts = *ui.fonts();

        if op.running {
            ui.painter().fill_rect(rect, colors.surface2);
            ui.painter().hline(rect.x, rect.y, rect.w, colors.line);

            let label = if op.cancel_requested {
                format!("Cancelling {}...", op.kind.verb())
            } else if op.items_total > 0 {
                format!(
                    "{} ({}/{}) {}",
                    op.kind.verb(),
                    op.items_done.min(op.items_total),
                    op.items_total,
                    op.current_item
                )
            } else {
                format!("{} {}", op.kind.verb(), op.current_item)
            };
            let mut st = fonts.body;
            st.color = colors.text.premultiplied();
            let text_w = (rect.w - 310.0).max(120.0);
            ui.painter().text_layout(
                Point::new(rect.x + 12.0, rect.y + 8.0),
                &label,
                st,
                &LayoutOptions {
                    max_width: Some(text_w),
                    wrap: Wrap::None,
                    align: Align::Left,
                    ellipsis: Ellipsis::End,
                    max_lines: Some(1),
                    ..LayoutOptions::default()
                },
            );

            let bar_r = RectF::new(rect.right() - 280.0, rect.y + 13.0, 176.0, 8.0);
            ui.painter().fill_round_rect(bar_r, 4.0, colors.line);
            ui.painter().fill_round_rect(
                RectF::new(
                    bar_r.x,
                    bar_r.y,
                    (bar_r.w * op.fraction()).max(4.0),
                    bar_r.h,
                ),
                4.0,
                colors.accent,
            );

            let cancel_r = RectF::new(rect.right() - 92.0, rect.y + 3.0, 82.0, 28.0);
            ui.with_rect(cancel_r, StackLayout::row(0.0), |ui| {
                if ui.button("Cancel").clicked {
                    self.ops.cancel();
                }
            });
        } else if let Some((msg, is_err)) = self.banner_message.clone() {
            let bg = if is_err {
                colors.danger.with_alpha(32)
            } else {
                colors.surface2
            };
            ui.painter().fill_rect(rect, bg);
            ui.painter().hline(rect.x, rect.y, rect.w, colors.line);
            let ic = if is_err { colors.danger } else { colors.ok };
            ui.painter().icon(
                if is_err { "error" } else { "check" },
                RectF::new(rect.x + 10.0, rect.y + 9.0, 16.0, 16.0),
                ic,
            );
            let mut st = fonts.body;
            st.color = if is_err {
                colors.danger.premultiplied()
            } else {
                colors.text.premultiplied()
            };
            ui.painter().text_layout(
                Point::new(rect.x + 32.0, rect.y + 8.0),
                &msg,
                st,
                &LayoutOptions {
                    max_width: Some((rect.w - 110.0).max(80.0)),
                    wrap: Wrap::None,
                    align: Align::Left,
                    ellipsis: Ellipsis::End,
                    max_lines: Some(1),
                    ..LayoutOptions::default()
                },
            );
            let dismiss_r = RectF::new(rect.right() - 72.0, rect.y + 3.0, 64.0, 28.0);
            ui.with_rect(dismiss_r, StackLayout::row(0.0), |ui| {
                if ui.flat_button("Close").clicked {
                    self.banner_message = None;
                }
            });
        }
    }

    fn draw_status_bar(&mut self, ui: &mut Ui<'_>, rect: RectF) {
        let colors = *ui.colors();
        let fonts = *ui.fonts();

        ui.painter().fill_rect(rect, colors.surface2);
        ui.painter().hline(rect.x, rect.y, rect.w, colors.line);

        let total = self.entries.len();
        let left = if !self.selected_paths.is_empty() {
            let sel_n = self.selected_paths.len();
            let sel_bytes = self.selected_bytes;
            if sel_bytes > 0 {
                format!(
                    "{sel_n} of {total} selected ({})",
                    model::format_size(sel_bytes)
                )
            } else {
                format!("{sel_n} of {total} selected")
            }
        } else if !self.search_query.trim().is_empty() && !self.in_trash {
            if self.search_running {
                format!("Searching... {total} matches")
            } else {
                format!("{total} {}", if total == 1 { "match" } else { "matches" })
            }
        } else {
            format!("{total} {}", if total == 1 { "item" } else { "items" })
        };

        let mut right_parts: Vec<String> = Vec::new();
        if let Some(ref clip) = self.clipboard {
            let verb = match clip.mode {
                ClipboardMode::Copy => "copied",
                ClipboardMode::Cut => "cut",
            };
            right_parts.push(format!("{} {verb}", clip.paths.len()));
        }
        if let Some(free) = self.current_dir_free_space {
            right_parts.push(format!("{} free", model::format_size(free)));
        }
        let right = right_parts.join("  |  ");

        let mut st = fonts.caption;
        st.color = colors.text2.premultiplied();
        ui.painter()
            .text(Point::new(rect.x + 12.0, rect.y + 6.0), left, st);
        let rw = ui.measure_text(&right, st).w;
        ui.painter().text(
            Point::new((rect.right() - rw - 12.0).max(rect.x + 160.0), rect.y + 6.0),
            right,
            st,
        );
    }

    fn draw_overlays(&mut self, ui: &mut Ui<'_>, op: &OpProgress) {
        // 1. Context menu.
        if self.context_menu.open {
            let has_target = self.context_menu.target_path.is_some();
            let mut items: Vec<MenuItem> = Vec::new();
            if self.in_trash {
                if has_target {
                    items.push(MenuItem::new("Restore"));
                    items.push(MenuItem::new("Delete Permanently"));
                    items.push(MenuItem::separator());
                    items.push(MenuItem::new("Properties").shortcut("Alt+Enter"));
                } else {
                    items.push(MenuItem::new("Empty Trash"));
                    items.push(MenuItem::new("Refresh").shortcut("F5"));
                }
            } else if has_target {
                items.push(MenuItem::new("Open").shortcut("Enter"));
                items.push(MenuItem::new("Rename").shortcut("F2"));
                items.push(MenuItem::separator());
                items.push(MenuItem::new("Cut").shortcut("Ctrl+X"));
                items.push(MenuItem::new("Copy").shortcut("Ctrl+C"));
                items.push(MenuItem::new("Duplicate").shortcut("Ctrl+D"));
                items.push(MenuItem::separator());
                items.push(MenuItem::new("Move to Trash").shortcut("Del"));
                items.push(MenuItem::new("Delete Permanently").shortcut("Shift+Del"));
                items.push(MenuItem::separator());
                items.push(MenuItem::new("Properties").shortcut("Alt+Enter"));
            } else {
                if self.clipboard.is_some() {
                    items.push(MenuItem::new("Paste").shortcut("Ctrl+V"));
                    items.push(MenuItem::separator());
                }
                items.push(MenuItem::new("New Folder").shortcut("Ctrl+Shift+N"));
                items.push(MenuItem::new("New File"));
                items.push(MenuItem::separator());
                items.push(
                    MenuItem::new(if self.config.show_hidden {
                        "Hide Hidden Files"
                    } else {
                        "Show Hidden Files"
                    })
                    .shortcut("Ctrl+H"),
                );
                items.push(MenuItem::new("Refresh").shortcut("F5"));
                items.push(MenuItem::new("Properties").shortcut("Alt+Enter"));
            }

            let popup_id = ui.make_id("files_context_menu");
            let anchor = self.context_menu.anchor;
            let picked = ui.context_menu_at(popup_id, anchor, &mut self.context_menu.open, &items);
            if let Some(i) = picked {
                let label = items[i].label.as_str();
                match label {
                    "Open" => {
                        if let Some(ref p) = self.context_menu.target_path.clone()
                            && let Some(idx) = self.entries.iter().position(|e| &e.path == p)
                        {
                            self.activate_entry(idx);
                        }
                    }
                    "Rename" => self.begin_inline_rename(),
                    "Cut" => self.cut_selected(),
                    "Copy" => self.copy_selected(),
                    "Paste" => self.paste_into_current(),
                    "Duplicate" => self.duplicate_selected(),
                    "Move to Trash" => self.trash_selected(),
                    "Delete Permanently" => self.request_permanent_delete_selected(),
                    "Restore" => self.restore_selected_from_trash(),
                    "Empty Trash" => self.request_empty_trash(),
                    "New Folder" => self.open_create_dialog(CreateKind::Folder),
                    "New File" => self.open_create_dialog(CreateKind::File),
                    "Show Hidden Files" | "Hide Hidden Files" => self.toggle_hidden(),
                    "Refresh" => {
                        self.reload_current_dir();
                        self.refresh_places();
                    }
                    "Properties" => {
                        let target = self
                            .context_menu
                            .target_path
                            .clone()
                            .unwrap_or_else(|| self.current_dir.clone());
                        self.open_properties_for(&target);
                    }
                    _ => {}
                }
            }
        }

        // 2. Conflict resolution dialog (from background OpManager).
        if let Some(ref conflict) = op.conflict {
            let dw = (self.last_window_size.w - 48.0).clamp(360.0, 480.0);
            let dh = 236.0;
            let spec = DialogSpec {
                id: ui.make_id("files_conflict_dialog"),
                title: String::from("File Already Exists"),
                size: Size::new(dw, dh),
                modal: true,
                native_window: false,
            };
            let dest_name = path::file_name(&conflict.dest_path).unwrap_or(&conflict.dest_path);
            let mut decision: Option<ConflictChoice> = None;
            let mut cancel_all = false;
            ui.dialog(spec, |ui| {
                ui.label(&format!(
                    "\"{dest_name}\" already exists in the destination folder."
                ));
                ui.label_styled(
                    &format!(
                        "New item: {}   Existing item: {}",
                        model::format_size(conflict.source_size),
                        model::format_size(conflict.dest_size),
                    ),
                    LabelStyle::Secondary,
                );
                ui.space(6.0);
                if conflict.remaining_items > 1 {
                    ui.checkbox(
                        "Apply this choice to all remaining conflicts",
                        &mut self.conflict_apply_all,
                    );
                    ui.space(6.0);
                }
                ui.row(|ui| {
                    if ui.primary_button("Replace").clicked {
                        decision = Some(ConflictChoice::Replace);
                    }
                    if ui.button("Keep Both").clicked {
                        decision = Some(ConflictChoice::KeepBoth);
                    }
                    if ui.button("Skip").clicked {
                        decision = Some(ConflictChoice::Skip);
                    }
                    if ui.flat_button("Cancel").clicked {
                        cancel_all = true;
                    }
                });
            });
            if cancel_all {
                self.ops.cancel();
            } else if let Some(choice) = decision {
                self.ops
                    .resolve_conflict(conflict.conflict_id, choice, self.conflict_apply_all);
            }
        }

        // 3. New Folder / New File dialog.
        if self.create_dialog.is_some() {
            let kind = self.create_dialog.as_ref().unwrap().kind;
            let title = match kind {
                CreateKind::Folder => "New Folder",
                CreateKind::File => "New File",
            };
            let spec = DialogSpec {
                id: ui.make_id("files_create_dialog"),
                title: String::from(title),
                size: Size::new(380.0, 178.0),
                modal: true,
                native_window: false,
            };
            let mut submit = false;
            let mut cancel = false;
            ui.dialog(spec, |ui| {
                if let Some(ref mut dlg) = self.create_dialog {
                    let fid = ui.make_id(("text_field", "Name"));
                    if dlg.focus_requested {
                        ui.request_focus(fid);
                        dlg.focus_requested = false;
                    }
                    let resp = ui.text_field("Name", &mut dlg.name);
                    if resp.focused
                        && (ui.input().key_pressed(KEY_ENTER)
                            || ui.input().key_pressed(KEY_KPENTER))
                    {
                        submit = true;
                    }
                    if let Some(ref err) = dlg.error {
                        ui.label_styled(err, LabelStyle::Danger);
                    }
                    ui.space(8.0);
                    ui.row(|ui| {
                        if ui.primary_button("Create").clicked {
                            submit = true;
                        }
                        if ui.button("Cancel").clicked {
                            cancel = true;
                        }
                    });
                }
            });
            if submit {
                self.commit_create_dialog();
            } else if cancel {
                self.create_dialog = None;
            }
        }

        // 4. Permanent Delete / Empty Trash confirmation dialog.
        if let Some(modal) = self.confirm_modal.clone() {
            let (title, body, action_label) = match &modal {
                ConfirmModal::PermanentDelete { summary, .. } => {
                    ("Delete Permanently?", summary.clone(), "Delete Permanently")
                }
                ConfirmModal::EmptyTrash { count } => (
                    "Empty Trash?",
                    format!(
                        "Permanently delete all {count} {} in Trash? This cannot be undone.",
                        if *count == 1 { "item" } else { "items" }
                    ),
                    "Empty Trash",
                ),
            };
            let spec = DialogSpec {
                id: ui.make_id("files_confirm_modal"),
                title: String::from(title),
                size: Size::new(420.0, 168.0),
                modal: true,
                native_window: false,
            };
            let mut confirmed = false;
            let mut cancelled = false;
            ui.dialog(spec, |ui| {
                ui.label(&body);
                ui.space(12.0);
                ui.row(|ui| {
                    if ui.button("Cancel").clicked {
                        cancelled = true;
                    }
                    if ui.danger_button(action_label).clicked {
                        confirmed = true;
                    }
                });
            });
            if cancelled {
                self.confirm_modal = None;
            } else if confirmed {
                self.confirm_modal = None;
                match modal {
                    ConfirmModal::PermanentDelete {
                        paths, from_trash, ..
                    } => {
                        if from_trash {
                            let names: Vec<String> = paths
                                .iter()
                                .filter_map(|p| path::file_name(p).map(String::from))
                                .collect();
                            match self
                                .ops
                                .start_delete_from_trash(names, self.trash_root.clone())
                            {
                                Ok(_) => self.last_op_running = true,
                                Err(e) => self.set_error(e),
                            }
                        } else {
                            match self.ops.start_permanent_delete(paths) {
                                Ok(_) => self.last_op_running = true,
                                Err(e) => self.set_error(e),
                            }
                        }
                    }
                    ConfirmModal::EmptyTrash { .. } => {
                        match self.ops.start_empty_trash(self.trash_root.clone()) {
                            Ok(_) => self.last_op_running = true,
                            Err(e) => self.set_error(e),
                        }
                    }
                }
            }
        }

        // 5. Properties & Permissions Editor dialog.
        if self.properties_dialog.is_some() {
            let dw = (self.last_window_size.w - 40.0).clamp(380.0, 480.0);
            let dh = (self.last_window_size.h - 40.0).clamp(320.0, 354.0);
            let spec = DialogSpec {
                id: ui.make_id("files_properties_dialog"),
                title: String::from("Properties"),
                size: Size::new(dw, dh),
                modal: true,
                native_window: false,
            };
            let mut apply_perms = false;
            let mut close_dlg = false;
            ui.dialog(spec, |ui| {
                if let Some(ref mut prop) = self.properties_dialog {
                    ui.label_styled(&prop.name, LabelStyle::SectionTitle);
                    ui.label_styled(
                        &format!(
                            "Type: {}   Size: {}",
                            prop.type_label,
                            model::format_size(prop.size)
                        ),
                        LabelStyle::Secondary,
                    );
                    ui.label_styled(&format!("Path: {}", prop.path), LabelStyle::Caption);
                    if let Some(ref target) = prop.symlink_target {
                        ui.label_styled(&format!("Link target: {target}"), LabelStyle::Caption);
                    }
                    if let Some(ref orig) = prop.trash_original {
                        ui.label_styled(&format!("Original path: {orig}"), LabelStyle::Caption);
                    }
                    if let Some(ref del) = prop.trash_deleted {
                        ui.label_styled(&format!("Deleted: {del}"), LabelStyle::Caption);
                    }
                    ui.label_styled(
                        &format!(
                            "Modified: {}   Owner: {}:{}   Links: {}",
                            model::format_time_short(prop.modified_secs),
                            prop.uid,
                            prop.gid,
                            prop.nlink
                        ),
                        LabelStyle::Caption,
                    );

                    ui.space(8.0);
                    let rwx = model::format_mode_rwx(prop.edit_mode, prop.is_dir, prop.is_symlink);
                    ui.label_styled(
                        &format!("Permissions: {rwx} ({:03o})", prop.edit_mode),
                        LabelStyle::Strong,
                    );

                    // Owner / Group / Others checkboxes.
                    let rows = [
                        ("Owner", 0o400u32, 0o200u32, 0o100u32),
                        ("Group", 0o040u32, 0o020u32, 0o010u32),
                        ("Others", 0o004u32, 0o002u32, 0o001u32),
                    ];
                    for (who, r_bit, w_bit, x_bit) in rows {
                        ui.row(|ui| {
                            let mut r = (prop.edit_mode & r_bit) != 0;
                            let mut w = (prop.edit_mode & w_bit) != 0;
                            let mut x = (prop.edit_mode & x_bit) != 0;
                            ui.label_styled(who, LabelStyle::Strong);
                            ui.checkbox(&format!("{who} Read"), &mut r);
                            ui.checkbox(&format!("{who} Write"), &mut w);
                            ui.checkbox(&format!("{who} Execute"), &mut x);
                            set_bit(&mut prop.edit_mode, r_bit, r);
                            set_bit(&mut prop.edit_mode, w_bit, w);
                            set_bit(&mut prop.edit_mode, x_bit, x);
                        });
                    }

                    if let Some(ref err) = prop.error {
                        ui.label_styled(err, LabelStyle::Danger);
                    }
                    ui.space(8.0);
                    let dirty = prop.edit_mode != prop.original_mode && !prop.is_symlink;
                    ui.row(|ui| {
                        ui.with_disabled(!dirty, |ui| {
                            if ui.primary_button("Apply Permissions").clicked {
                                apply_perms = true;
                            }
                        });
                        if ui.button("Close").clicked {
                            close_dlg = true;
                        }
                    });
                }
            });

            if apply_perms {
                let mut updated_mode: Option<u32> = None;
                if let Some(ref mut prop) = self.properties_dialog {
                    match ops::set_entry_mode(&prop.path, prop.edit_mode) {
                        Ok(()) => {
                            prop.original_mode = prop.edit_mode;
                            prop.error = None;
                            updated_mode = Some(prop.edit_mode);
                        }
                        Err(err) => {
                            prop.error = Some(err);
                        }
                    }
                }
                if let Some(mode) = updated_mode {
                    self.reload_current_dir();
                    self.set_notice(format!("Updated permissions to {mode:03o}."));
                }
            }
            if close_dlg {
                self.properties_dialog = None;
            }
        }
    }
}

impl App for FilesApp {
    fn update(&mut self, ui: &mut Ui<'_>) {
        self.poll_background_state();
        self.drop_target_rects.clear();
        self.visible_item_rects.clear();

        let win = ui.window_size();
        if (win.w - self.last_window_size.w).abs() > 1.0
            || (win.h - self.last_window_size.h).abs() > 1.0
        {
            self.last_window_size = win;
            self.config.window_width = round_nonneg_f32(win.w);
            self.config.window_height = round_nonneg_f32(win.h);
        }

        // Handle keyboard navigation and shortcuts.
        self.handle_keyboard(ui);

        let op_snap = self.ops.snapshot();
        let show_banner = op_snap.running || self.banner_message.is_some();
        let banner_h = if show_banner { BANNER_HEIGHT } else { 0.0 };

        let sidebar_w = if win.w < 540.0 {
            0.0
        } else {
            self.config
                .sidebar_width
                .clamp(150.0, (win.w * 0.35).max(160.0))
        };

        let full_rect = RectF::new(0.0, 0.0, win.w, win.h);
        ui.with_rect(full_rect, StackLayout::column(0.0), |ui| {
            // 1. Top toolbar.
            let toolbar_r = RectF::new(0.0, 0.0, win.w, TOOLBAR_HEIGHT);
            self.draw_toolbar(ui, toolbar_r);

            // 2. Body (sidebar + main file pane).
            let body_y = TOOLBAR_HEIGHT;
            let body_h = (win.h - TOOLBAR_HEIGHT - banner_h - STATUSBAR_HEIGHT).max(80.0);
            if sidebar_w > 0.0 {
                let side_r = RectF::new(0.0, body_y, sidebar_w, body_h);
                self.draw_sidebar(ui, side_r);
            }
            let main_r = RectF::new(sidebar_w, body_y, (win.w - sidebar_w).max(120.0), body_h);
            self.draw_main_pane(ui, main_r);

            // 3. Operation progress or notice/error banner.
            if show_banner {
                let ban_r = RectF::new(0.0, body_y + body_h, win.w, banner_h);
                self.draw_banner_if_needed(ui, ban_r, &op_snap);
            }

            // 4. Bottom status bar.
            let sb_r = RectF::new(0.0, win.h - STATUSBAR_HEIGHT, win.w, STATUSBAR_HEIGHT);
            self.draw_status_bar(ui, sb_r);

            // 5. Popups & modal dialogs.
            self.draw_overlays(ui, &op_snap);
        });
    }

    fn on_event(&mut self, event: &UiEvent) {
        if let UiEvent::Configure { width, height, .. } = event {
            self.config.window_width = round_nonneg_f32(*width);
            self.config.window_height = round_nonneg_f32(*height);
        }
    }

    fn on_close_requested(&mut self) -> bool {
        self.ops.shutdown_and_join();
        self.save_config();
        true
    }
}

fn compute_list_columns(total_w: f32) -> [f32; 4] {
    let w = total_w.max(320.0);
    let size_w = (w * 0.13).clamp(76.0, 110.0);
    let type_w = (w * 0.18).clamp(96.0, 150.0);
    let mod_w = (w * 0.21).clamp(124.0, 165.0);
    let name_w = (w - size_w - type_w - mod_w).max(120.0);
    [name_w, size_w, type_w, mod_w]
}

fn rects_intersect(a: RectF, b: RectF) -> bool {
    a.x < b.right() && a.right() > b.x && a.y < b.bottom() && a.bottom() > b.y
}

fn set_bit(bits: &mut u32, mask: u32, on: bool) {
    if on {
        *bits |= mask;
    } else {
        *bits &= !mask;
    }
}

fn round_nonneg_f32(v: f32) -> f32 {
    if v <= 0.0 {
        0.0
    } else {
        (v + 0.5) as u32 as f32
    }
}
