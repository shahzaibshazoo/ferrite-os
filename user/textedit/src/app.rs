//! Graphical text and source code editor application (`fe-ui::App`).

use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use core::time::Duration;

use fe_abi::input::{
    KEY_0, KEY_A, KEY_BACKSPACE, KEY_C, KEY_DELETE, KEY_DOWN, KEY_END, KEY_ENTER, KEY_EQUAL,
    KEY_ESC, KEY_F, KEY_F3, KEY_G, KEY_H, KEY_HOME, KEY_LEFT, KEY_MINUS, KEY_N, KEY_O,
    KEY_PAGEDOWN, KEY_PAGEUP, KEY_RIGHT, KEY_S, KEY_T, KEY_TAB, KEY_UP, KEY_V, KEY_W, KEY_X, KEY_Y,
    KEY_Z,
};
use fe_font::TextStyle;
use fe_gfx::Color;
use fe_ui::{
    App, DialogSpec, EditBuffer, FileChooserMode, FileChooserResult, KeyAction, Point,
    PointerButton, PointerShape, Proxy, RectF, Size, StackLayout, TextFieldOptions, Ui, UiEvent,
};
use fe_ulib::sync::{Condvar, Mutex};
use fe_ulib::thread::{self, JoinHandle};

use crate::config::{DEFAULT_FONT_SIZE, EditorConfig, LaunchArgs, MAX_FONT_SIZE, MIN_FONT_SIZE};
use crate::document::{
    Document, SYNC_WORD_COUNT_LIMIT, basename, count_words_buffer, wrap_line_ranges,
};
use crate::search::{
    ASYNC_SEARCH_THRESHOLD, CompiledQuery, SearchMatch, SearchOptions, SearchResults, SearchWorker,
};
use crate::storage::{
    DiskStamp, Encoding, LineEnding, LoadedFile, MAX_OPEN_BYTES, RecoveryEntry, atomic_save_buffer,
    default_recovery_dir, load_file, remove_recovery_snapshot, scan_recovery_dir,
    write_recovery_snapshot,
};
use crate::syntax::{ALL_LANGUAGES, Language, Token, token_color, tokenize_line};

const TOOLBAR_H: f32 = 40.0;
const TABBAR_H: f32 = 34.0;
const STATUSBAR_H: f32 = 26.0;
const BANNER_H: f32 = 36.0;
const FIND_ROW_H: f32 = 38.0;
const GOTO_BAR_H: f32 = 38.0;
const SCROLLBAR_W: f32 = 12.0;

/// File size threshold above which load/save runs on the background I/O worker.
const ASYNC_IO_THRESHOLD: u64 = 256 * 1024;

/// Configuration options passed when constructing [`TextEditApp`].
pub struct TextEditOptions {
    /// Initial editor settings (usually loaded from `~/.config/textedit/config.conf`).
    pub config: EditorConfig,
    /// Path where config updates are persisted.
    pub config_path: Option<String>,
    /// Directory where crash-recovery snapshots are stored and scanned.
    pub recovery_dir: Option<String>,
    /// Parsed command-line arguments.
    pub launch: LaunchArgs,
    /// Optional event-loop proxy used to wake the UI thread when background tasks finish.
    pub proxy: Option<Proxy>,
}

impl TextEditOptions {
    /// Builds options from the current process environment and parsed [`LaunchArgs`].
    pub fn from_env(launch: LaunchArgs, proxy: Option<Proxy>) -> Self {
        let config_path = EditorConfig::default_path();
        let config = match config_path.as_deref() {
            Some(p) => EditorConfig::load_file(p),
            None => EditorConfig::default(),
        };
        Self {
            config,
            config_path,
            recovery_dir: default_recovery_dir(),
            launch,
            proxy,
        }
    }
}

enum IoTask {
    Load {
        doc_id: u64,
        path: String,
        read_only: bool,
    },
    Save {
        doc_id: u64,
        path: String,
        buffer: EditBuffer,
        encoding: Encoding,
        line_ending: LineEnding,
        saved_rev: u64,
    },
    WordCount {
        doc_id: u64,
        revision: u64,
        buffer: EditBuffer,
    },
    SaveRecovery {
        doc_id: u64,
        revision: u64,
        recovery_dir: String,
        key: String,
        original_path: Option<String>,
        title: String,
        encoding: Encoding,
        line_ending: LineEnding,
        buffer: EditBuffer,
    },
}

enum IoOutcome {
    Loaded {
        doc_id: u64,
        path: String,
        read_only: bool,
        result: Result<LoadedFile, String>,
    },
    Saved {
        doc_id: u64,
        path: String,
        saved_rev: u64,
        result: Result<DiskStamp, String>,
    },
    WordCounted {
        doc_id: u64,
        revision: u64,
        words: usize,
    },
    RecoverySaved {
        doc_id: u64,
        revision: u64,
        result: Result<String, String>,
    },
}

struct IoShared {
    queue: Vec<IoTask>,
    done: Vec<IoOutcome>,
    shutdown: bool,
}

struct IoWorker {
    shared: Arc<(Mutex<IoShared>, Condvar)>,
    handle: Option<JoinHandle<()>>,
}

impl IoWorker {
    fn new(proxy: Option<Proxy>) -> Self {
        let shared = Arc::new((
            Mutex::new(IoShared {
                queue: Vec::new(),
                done: Vec::new(),
                shutdown: false,
            }),
            Condvar::new(),
        ));
        let bg = Arc::clone(&shared);
        let handle = thread::Builder::new()
            .name(String::from("textedit-io"))
            .spawn(move || {
                loop {
                    let task =
                        {
                            let mut g = match bg.0.lock() {
                                Ok(g) => g,
                                Err(p) => p.into_inner(),
                            };
                            while g.queue.is_empty() && !g.shutdown {
                                g = match bg.1.wait(g) {
                                    Ok(g) => g,
                                    Err(p) => p.into_inner(),
                                };
                            }
                            if g.shutdown {
                                break;
                            }
                            if let Some(pos) = g.queue.iter().position(|t| {
                                matches!(t, IoTask::Load { .. } | IoTask::Save { .. })
                            }) {
                                g.queue.remove(pos)
                            } else {
                                g.queue.remove(0)
                            }
                        };
                    let outcome = match task {
                        IoTask::Load {
                            doc_id,
                            path,
                            read_only,
                        } => {
                            let result = load_file(&path);
                            IoOutcome::Loaded {
                                doc_id,
                                path,
                                read_only,
                                result,
                            }
                        }
                        IoTask::Save {
                            doc_id,
                            path,
                            buffer,
                            encoding,
                            line_ending,
                            saved_rev,
                        } => {
                            let result = atomic_save_buffer(&path, &buffer, encoding, line_ending);
                            IoOutcome::Saved {
                                doc_id,
                                path,
                                saved_rev,
                                result,
                            }
                        }
                        IoTask::WordCount {
                            doc_id,
                            revision,
                            buffer,
                        } => {
                            let words = count_words_buffer(&buffer);
                            IoOutcome::WordCounted {
                                doc_id,
                                revision,
                                words,
                            }
                        }
                        IoTask::SaveRecovery {
                            doc_id,
                            revision,
                            recovery_dir,
                            key,
                            original_path,
                            title,
                            encoding,
                            line_ending,
                            buffer,
                        } => {
                            let result = write_recovery_snapshot(
                                &recovery_dir,
                                &key,
                                original_path.as_deref(),
                                &title,
                                encoding,
                                line_ending,
                                &buffer,
                            );
                            IoOutcome::RecoverySaved {
                                doc_id,
                                revision,
                                result,
                            }
                        }
                    };
                    {
                        let mut g = match bg.0.lock() {
                            Ok(g) => g,
                            Err(p) => p.into_inner(),
                        };
                        g.done.push(outcome);
                    }
                    if let Some(ref p) = proxy {
                        p.wake();
                    }
                }
            })
            .ok();
        Self { shared, handle }
    }

    fn submit(&self, task: IoTask) {
        let mut g = match self.shared.0.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        match &task {
            IoTask::WordCount { doc_id, .. } => {
                let target = *doc_id;
                g.queue.retain(
                    |t| !matches!(t, IoTask::WordCount { doc_id, .. } if *doc_id == target),
                );
            }
            IoTask::SaveRecovery { doc_id, .. } => {
                let target = *doc_id;
                g.queue.retain(
                    |t| !matches!(t, IoTask::SaveRecovery { doc_id, .. } if *doc_id == target),
                );
            }
            _ => {}
        }
        g.queue.push(task);
        self.shared.1.notify_one();
    }

    fn drain_done(&self) -> Vec<IoOutcome> {
        let mut g = match self.shared.0.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        core::mem::take(&mut g.done)
    }
}

impl Drop for IoWorker {
    fn drop(&mut self) {
        {
            let mut g = match self.shared.0.lock() {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
            g.shutdown = true;
            g.queue.clear();
            self.shared.1.notify_all();
        }
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ActiveDialog {
    None,
    OpenFile {
        path_input: String,
    },
    SaveFile {
        doc_id: u64,
        path_input: String,
        close_after: bool,
        quit_after: bool,
    },
    UnsavedTab {
        doc_id: u64,
    },
    UnsavedQuit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ActivePopup {
    None,
    RecentFiles,
    LanguagePicker,
}

#[derive(Clone, Debug)]
struct NoticeBanner {
    text: String,
    is_error: bool,
}

/// Graphical text and source code editor implementing [`fe_ui::App`].
pub struct TextEditApp {
    config: EditorConfig,
    config_path: Option<String>,
    recovery_dir: Option<String>,
    docs: Vec<Document>,
    active_tab: usize,
    next_doc_id: u64,
    next_untitled_num: usize,

    // Find & Replace state.
    find_open: bool,
    replace_open: bool,
    find_query: String,
    replace_text: String,
    find_options: SearchOptions,
    find_focus_requested: bool,
    search_matches: Vec<SearchMatch>,
    search_truncated: bool,
    search_error: Option<String>,
    search_active_idx: Option<usize>,
    search_doc_id: u64,
    search_doc_rev: u64,
    search_last_query: String,
    search_last_opts: SearchOptions,
    search_pending_gen: Option<u64>,
    search_worker: SearchWorker,

    // Go to line bar state.
    goto_open: bool,
    goto_input: String,
    goto_focus_requested: bool,

    // Dialogs, popups, banners, recovery.
    dialog: ActiveDialog,
    popup: ActivePopup,
    notice: Option<NoticeBanner>,
    pending_recovery: Vec<RecoveryEntry>,

    // Background workers & timers.
    io_worker: IoWorker,
    last_disk_poll: Duration,
    last_recovery_save: Duration,
    last_window_size: Size,
    editor_dragging: bool,
    scrollbar_dragging: bool,
    scrollbar_drag_start_y: f32,
    scrollbar_drag_start_scroll: f32,
    pending_clipboard_paste: Option<(u64, Duration)>,
    local_clipboard: String,
    allow_close_now: bool,
    request_close_after_save: bool,
    refocus_canvas_requested: bool,
    last_elapsed: Duration,
    token_scratch: Vec<Token>,
    rendered_rows: Vec<RenderedVisualRow>,
    rendered_rows_key: Option<RenderedRowsKey>,
    last_canvas_rect: RectF,
    last_char_w: f32,
    last_line_h: f32,
    last_gutter_w: f32,
    initial_line_pending: Option<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RenderedRowsKey {
    doc_id: u64,
    edit_revision: u64,
    soft_wrap: bool,
    wrap_cols: usize,
    tab_w: usize,
    scroll_y_bits: u32,
}

#[derive(Clone, Copy, Debug)]
struct RenderedVisualRow {
    line_idx: usize,
    seg_start: usize,
    seg_end: usize,
    abs_start: usize,
    y: f32,
}

impl TextEditApp {
    /// Creates a new editor instance from [`TextEditOptions`].
    pub fn new(mut opts: TextEditOptions) -> Self {
        opts.config.sanitize();
        let pending_recovery = match opts.recovery_dir.as_deref() {
            Some(dir) => scan_recovery_dir(dir),
            None => Vec::new(),
        };
        let search_worker = SearchWorker::new(opts.proxy.clone());
        let io_worker = IoWorker::new(opts.proxy);
        let initial_size = Size::new(opts.config.window_width, opts.config.window_height);
        let mut app = Self {
            config: opts.config,
            config_path: opts.config_path,
            recovery_dir: opts.recovery_dir,
            docs: Vec::new(),
            active_tab: 0,
            next_doc_id: 1,
            next_untitled_num: 1,

            find_open: false,
            replace_open: false,
            find_query: String::new(),
            replace_text: String::new(),
            find_options: SearchOptions::default(),
            find_focus_requested: false,
            search_matches: Vec::new(),
            search_truncated: false,
            search_error: None,
            search_active_idx: None,
            search_doc_id: 0,
            search_doc_rev: u64::MAX,
            search_last_query: String::new(),
            search_last_opts: SearchOptions::default(),
            search_pending_gen: None,
            search_worker,

            goto_open: false,
            goto_input: String::new(),
            goto_focus_requested: false,

            dialog: ActiveDialog::None,
            popup: ActivePopup::None,
            notice: None,
            pending_recovery,

            io_worker,
            last_disk_poll: Duration::ZERO,
            last_recovery_save: Duration::ZERO,
            last_window_size: initial_size,
            editor_dragging: false,
            scrollbar_dragging: false,
            scrollbar_drag_start_y: 0.0,
            scrollbar_drag_start_scroll: 0.0,
            pending_clipboard_paste: None,
            local_clipboard: String::new(),
            allow_close_now: false,
            request_close_after_save: false,
            refocus_canvas_requested: false,
            last_elapsed: Duration::ZERO,
            token_scratch: Vec::with_capacity(64),
            rendered_rows: Vec::with_capacity(64),
            rendered_rows_key: None,
            last_canvas_rect: RectF::new(0.0, 0.0, 800.0, 500.0),
            last_char_w: 8.0,
            last_line_h: 19.0,
            last_gutter_w: 52.0,
            initial_line_pending: opts.launch.initial_line,
        };

        if opts.launch.files.is_empty() {
            app.new_tab(opts.launch.read_only);
        } else {
            for path in opts.launch.files {
                app.open_path(&path, opts.launch.read_only);
            }
            if app.docs.is_empty() {
                app.new_tab(opts.launch.read_only);
            }
            if let Some(ln) = app.initial_line_pending.take() {
                app.goto_line(ln, 1);
            }
        }
        app
    }

    /// Returns the active [`EditorConfig`].
    pub fn config(&self) -> &EditorConfig {
        &self.config
    }

    /// Returns the number of open tabs.
    /// Activates tab `idx` when in bounds.
    pub fn activate_tab(&mut self, idx: usize) {
        if idx < self.docs.len() {
            self.active_tab = idx;
            self.invalidate_search_cache();
        }
    }

    /// Returns the number of open tabs.
    pub fn tab_count(&self) -> usize {
        self.docs.len()
    }

    /// Returns the index of the active tab.
    pub fn active_tab_index(&self) -> usize {
        self.active_tab
    }

    /// Returns a reference to the active [`Document`].
    pub fn active_doc(&self) -> &Document {
        &self.docs[self.active_tab.min(self.docs.len().saturating_sub(1))]
    }

    /// Returns a mutable reference to the active [`Document`].
    pub fn active_doc_mut(&mut self) -> &mut Document {
        let idx = self.active_tab.min(self.docs.len().saturating_sub(1));
        &mut self.docs[idx]
    }

    /// Returns all currently matched search spans for the active document.
    pub fn search_matches(&self) -> &[SearchMatch] {
        &self.search_matches
    }

    /// Returns the current search error message, if any.
    pub fn search_error(&self) -> Option<&str> {
        self.search_error.as_deref()
    }

    /// Returns whether the Find bar is open.
    pub fn is_find_open(&self) -> bool {
        self.find_open
    }

    /// Returns whether the Replace row is open.
    pub fn is_replace_open(&self) -> bool {
        self.replace_open
    }

    /// Returns whether the Go-to-Line bar is open.
    pub fn is_goto_open(&self) -> bool {
        self.goto_open
    }

    /// Returns whether any modal dialog (Open, Save, Unsaved changes) is currently open.
    pub fn has_active_dialog(&self) -> bool {
        self.dialog != ActiveDialog::None
    }

    /// Returns the count of pending crash-recovery entries awaiting user decision.
    pub fn pending_recovery_count(&self) -> usize {
        self.pending_recovery.len()
    }

    /// Returns the current banner notice message, if any.
    pub fn notice_text(&self) -> Option<&str> {
        self.notice.as_ref().map(|n| n.text.as_str())
    }

    /// Opens a new empty tab and activates it.
    pub fn new_tab(&mut self, read_only: bool) -> u64 {
        let id = self.next_doc_id;
        self.next_doc_id += 1;
        let num = self.next_untitled_num;
        self.next_untitled_num += 1;
        self.docs.push(Document::new_untitled(id, num, read_only));
        self.active_tab = self.docs.len() - 1;
        self.invalidate_search_cache();
        id
    }

    /// Opens `path` into an existing matching tab or a new tab (using background I/O for large files).
    pub fn open_path(&mut self, path: &str, force_read_only: bool) {
        if let Some(existing) = self
            .docs
            .iter()
            .position(|d| d.path.as_deref() == Some(path))
        {
            self.active_tab = existing;
            self.invalidate_search_cache();
            return;
        }

        // Check size up front to reject oversized files before allocating a tab and to offload large loads.
        let file_size = fe_ulib::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
        if file_size > MAX_OPEN_BYTES {
            self.set_error(format!(
                "File '{}' exceeds the {} MiB size limit.",
                basename(path),
                MAX_OPEN_BYTES / (1024 * 1024)
            ));
            return;
        }
        if file_size > ASYNC_IO_THRESHOLD {
            let id = self.alloc_tab_for_open(path, force_read_only);
            let pending_ln = self.initial_line_pending.take();
            if let Some(doc) = self.docs.iter_mut().find(|d| d.id == id) {
                doc.loading = true;
                doc.pending_goto_line = pending_ln;
            }
            self.io_worker.submit(IoTask::Load {
                doc_id: id,
                path: String::from(path),
                read_only: force_read_only,
            });
            return;
        }

        match load_file(path) {
            Ok(loaded) => {
                self.install_loaded_file(loaded, force_read_only);
            }
            Err(err) => {
                self.set_error(err);
            }
        }
    }

    fn alloc_tab_for_open(&mut self, path: &str, read_only: bool) -> u64 {
        let reuse_active = self.docs.len() == 1
            && self.docs[0].path.is_none()
            && !self.docs[0].dirty
            && self.docs[0].buffer.is_empty();
        if reuse_active {
            let doc = &mut self.docs[0];
            doc.path = Some(String::from(path));
            doc.title = basename(path);
            doc.read_only = read_only;
            return doc.id;
        }
        let id = self.next_doc_id;
        self.next_doc_id += 1;
        let mut doc = Document::new_untitled(id, self.next_untitled_num, read_only);
        doc.path = Some(String::from(path));
        doc.title = basename(path);
        self.docs.push(doc);
        self.active_tab = self.docs.len() - 1;
        id
    }

    fn install_loaded_file(&mut self, loaded: LoadedFile, force_read_only: bool) {
        let path_copy = loaded.path.clone();
        let reuse_active = self.docs.len() == 1
            && self.docs[0].path.is_none()
            && !self.docs[0].dirty
            && self.docs[0].buffer.is_empty();
        if reuse_active {
            self.docs[0].apply_loaded(loaded, force_read_only);
            self.active_tab = 0;
        } else {
            let id = self.next_doc_id;
            self.next_doc_id += 1;
            let doc = Document::from_loaded(id, loaded, force_read_only);
            self.docs.push(doc);
            self.active_tab = self.docs.len() - 1;
        }
        self.config.record_recent(&path_copy);
        self.persist_config();
        self.submit_word_count_now(self.active_tab);
        self.invalidate_search_cache();
        if let Some(ln) = self.initial_line_pending.take() {
            self.goto_line(ln, 1);
        }
    }

    /// Sets the active document text directly (helper for tests and scripted automation).
    pub fn set_active_text(&mut self, text: &str, language: Option<Language>) {
        let doc = self.active_doc_mut();
        doc.buffer = EditBuffer::from_text(text);
        doc.buffer.set_max_undo(256);
        doc.buffer.set_cursor(0, false);
        if let Some(lang) = language {
            doc.set_language(lang);
        }
        doc.edit_revision = doc.edit_revision.wrapping_add(1);
        doc.saved_revision = doc.edit_revision;
        doc.dirty = false;
        doc.refresh_word_count_if_small();
        self.submit_word_count_now(self.active_tab);
        self.invalidate_search_cache();
    }

    /// Sets the search query and options programmatically and triggers search.
    pub fn set_search_query(&mut self, query: &str, options: SearchOptions) {
        self.find_open = true;
        self.find_query = String::from(query);
        self.find_options = options;
        self.invalidate_search_cache();
        self.refresh_search_if_needed();
    }

    /// Sets the replacement string programmatically and opens the Replace row.
    pub fn set_replace_text(&mut self, text: &str) {
        self.find_open = true;
        self.replace_open = true;
        self.replace_text = String::from(text);
    }

    /// Jumps to 1-based `line` and 1-based `col` in the active document and scrolls to it.
    pub fn goto_line(&mut self, line: usize, col: usize) {
        self.active_doc_mut().goto_line_col(line, col);
        self.ensure_cursor_visible();
    }

    /// Sets read-only mode on the active tab.
    pub fn set_read_only(&mut self, ro: bool) {
        self.active_doc_mut().read_only = ro;
    }

    /// Toggles soft wrap and persists configuration.
    pub fn toggle_soft_wrap(&mut self) {
        self.config.soft_wrap = !self.config.soft_wrap;
        self.persist_config();
    }

    /// Toggles visible whitespace markers and persists configuration.
    pub fn toggle_show_whitespace(&mut self) {
        self.config.show_whitespace = !self.config.show_whitespace;
        self.persist_config();
    }

    /// Adjusts editor zoom font size by `delta` logical pixels.
    pub fn adjust_zoom(&mut self, delta: i32) {
        let next = (self.config.font_size as i32 + delta)
            .clamp(MIN_FONT_SIZE as i32, MAX_FONT_SIZE as i32) as u32;
        if next != self.config.font_size {
            self.config.font_size = next;
            self.persist_config();
        }
    }

    /// Resets editor zoom font size to [`DEFAULT_FONT_SIZE`].
    pub fn reset_zoom(&mut self) {
        if self.config.font_size != DEFAULT_FONT_SIZE {
            self.config.font_size = DEFAULT_FONT_SIZE;
            self.persist_config();
        }
    }

    /// Immediately writes crash-recovery snapshots for all dirty tabs.
    pub fn flush_recovery_now(&mut self) {
        let Some(ref rec_dir) = self.recovery_dir else {
            return;
        };
        for doc in &mut self.docs {
            if doc.dirty && doc.recovery_revision != doc.edit_revision && !doc.loading {
                let key = doc.recovery_key();
                if let Ok(path) = write_recovery_snapshot(
                    rec_dir,
                    &key,
                    doc.path.as_deref(),
                    &doc.title,
                    doc.encoding,
                    doc.line_ending,
                    &doc.buffer,
                ) {
                    doc.recovery_path = Some(path);
                    doc.recovery_revision = doc.edit_revision;
                }
            }
        }
    }

    fn flush_recovery_periodic(&mut self) {
        let Some(ref rec_dir) = self.recovery_dir else {
            return;
        };
        for doc in &mut self.docs {
            if !doc.dirty || doc.recovery_revision == doc.edit_revision || doc.loading {
                continue;
            }
            let key = doc.recovery_key();
            if doc.buffer.len_bytes() as u64 > ASYNC_IO_THRESHOLD {
                self.io_worker.submit(IoTask::SaveRecovery {
                    doc_id: doc.id,
                    revision: doc.edit_revision,
                    recovery_dir: rec_dir.clone(),
                    key,
                    original_path: doc.path.clone(),
                    title: doc.title.clone(),
                    encoding: doc.encoding,
                    line_ending: doc.line_ending,
                    buffer: doc.buffer.clone(),
                });
            } else if let Ok(path) = write_recovery_snapshot(
                rec_dir,
                &key,
                doc.path.as_deref(),
                &doc.title,
                doc.encoding,
                doc.line_ending,
                &doc.buffer,
            ) {
                doc.recovery_path = Some(path);
                doc.recovery_revision = doc.edit_revision;
            }
        }
    }

    /// Polls disk timestamps immediately across all open file-backed tabs.
    pub fn poll_disk_changes_now(&mut self) {
        for doc in &mut self.docs {
            doc.poll_external_change();
        }
    }

    /// Recovers all pending crash-recovery entries into tabs and removes their `.rec` files.
    pub fn recover_all_pending(&mut self) {
        let entries = core::mem::take(&mut self.pending_recovery);
        for entry in entries {
            let id = self.next_doc_id;
            self.next_doc_id += 1;
            let mut buffer = EditBuffer::from_text(&entry.text);
            buffer.set_max_undo(256);
            buffer.set_cursor(0, false);
            let first = buffer.line_to_string(0);
            let lang = Language::detect(entry.original_path.as_deref(), first.as_deref());
            let mut doc = Document::new_untitled(id, self.next_untitled_num, false);
            doc.buffer = buffer;
            doc.path = entry.original_path;
            doc.title = entry.title;
            doc.encoding = entry.encoding;
            doc.line_ending = entry.line_ending;
            doc.set_language(lang);
            doc.edit_revision = 1;
            doc.saved_revision = 0;
            doc.dirty = true;
            doc.refresh_word_count_if_small();
            remove_recovery_snapshot(&entry.recovery_path);

            let reuse = self.docs.len() == 1
                && self.docs[0].path.is_none()
                && !self.docs[0].dirty
                && self.docs[0].buffer.is_empty();
            if reuse {
                self.docs[0] = doc;
                self.active_tab = 0;
            } else {
                self.docs.push(doc);
                self.active_tab = self.docs.len() - 1;
            }
            self.submit_word_count_now(self.active_tab);
        }
        self.set_info(String::from(
            "Recovered unsaved work from the previous session.",
        ));
        self.invalidate_search_cache();
    }

    /// Discards all pending crash-recovery entries and deletes their files.
    pub fn discard_all_recovery(&mut self) {
        let entries = core::mem::take(&mut self.pending_recovery);
        for entry in entries {
            remove_recovery_snapshot(&entry.recovery_path);
        }
    }

    /// Saves the active document (opening Save As dialog if untitled).
    pub fn save_active(&mut self) {
        let idx = self.active_tab;
        self.save_tab(idx, false, false);
    }

    /// Opens the Save As file chooser dialog for the active document.
    pub fn save_active_as(&mut self) {
        let doc = self.active_doc();
        if doc.loading {
            self.set_error(String::from(
                "Document is still loading. Wait before saving.",
            ));
            return;
        }
        let initial = doc.path.clone().unwrap_or_else(|| {
            let home = fe_ulib::env::var("HOME").unwrap_or_else(|_| String::from("/tmp"));
            format!("{}/{}", home.trim_end_matches('/'), doc.title)
        });
        self.dialog = ActiveDialog::SaveFile {
            doc_id: doc.id,
            path_input: initial,
            close_after: false,
            quit_after: false,
        };
    }

    fn save_tab(&mut self, idx: usize, close_after: bool, quit_after: bool) {
        let Some(doc) = self.docs.get(idx) else {
            return;
        };
        if doc.loading {
            self.set_error(String::from(
                "Document is still loading. Wait before saving.",
            ));
            return;
        }
        if doc.read_only {
            self.set_error(String::from(
                "This document is read-only. Turn off Read-Only or use Save As.",
            ));
            return;
        }
        let doc_id = doc.id;
        let Some(path) = doc.path.clone() else {
            let home = fe_ulib::env::var("HOME").unwrap_or_else(|_| String::from("/tmp"));
            let suggested = format!("{}/untitled.txt", home.trim_end_matches('/'));
            self.dialog = ActiveDialog::SaveFile {
                doc_id,
                path_input: suggested,
                close_after,
                quit_after,
            };
            return;
        };
        self.save_doc_to_path(doc_id, path, close_after, quit_after);
    }

    fn save_doc_to_path(&mut self, doc_id: u64, path: String, close_after: bool, quit_after: bool) {
        let Some(idx) = self.docs.iter().position(|d| d.id == doc_id) else {
            return;
        };
        if self.docs[idx].loading {
            self.set_error(String::from(
                "Document is still loading. Wait before saving.",
            ));
            return;
        }
        let len = self.docs[idx].buffer.len_bytes() as u64;
        let encoding = self.docs[idx].encoding;
        let line_ending = self.docs[idx].line_ending;
        let saved_rev = self.docs[idx].edit_revision;

        if len > ASYNC_IO_THRESHOLD && !close_after && !quit_after {
            let snap = self.docs[idx].buffer.clone();
            self.docs[idx].saving = true;
            self.io_worker.submit(IoTask::Save {
                doc_id,
                path,
                buffer: snap,
                encoding,
                line_ending,
                saved_rev,
            });
            return;
        }

        match atomic_save_buffer(&path, &self.docs[idx].buffer, encoding, line_ending) {
            Ok(stamp) => {
                if let Some(rec) = self.docs[idx].recovery_path.take() {
                    remove_recovery_snapshot(&rec);
                }
                self.docs[idx].mark_saved(path.clone(), stamp, saved_rev);
                self.config.record_recent(&path);
                self.persist_config();
                self.set_info(format!("Saved '{}'.", basename(&path)));
                if close_after {
                    self.force_close_tab_by_id(doc_id);
                }
                if quit_after {
                    self.try_finish_quit();
                }
            }
            Err(err) => {
                self.set_error(err);
            }
        }
    }

    /// Requests closing tab `idx`, showing an unsaved-changes dialog when dirty.
    pub fn request_close_tab(&mut self, idx: usize) {
        let Some(doc) = self.docs.get(idx) else {
            return;
        };
        if doc.dirty {
            self.active_tab = idx;
            self.dialog = ActiveDialog::UnsavedTab { doc_id: doc.id };
        } else {
            let id = doc.id;
            self.force_close_tab_by_id(id);
        }
    }

    fn force_close_tab_by_id(&mut self, doc_id: u64) {
        if let Some(pos) = self.docs.iter().position(|d| d.id == doc_id) {
            if let Some(rec) = self.docs[pos].recovery_path.take() {
                remove_recovery_snapshot(&rec);
            }
            self.docs.remove(pos);
            if self.docs.is_empty() {
                self.new_tab(false);
            } else if self.active_tab >= self.docs.len() {
                self.active_tab = self.docs.len() - 1;
            }
            self.invalidate_search_cache();
        }
    }

    fn try_finish_quit(&mut self) {
        if self.docs.iter().any(|d| d.dirty) {
            self.dialog = ActiveDialog::UnsavedQuit;
        } else {
            self.allow_close_now = true;
            self.request_close_after_save = true;
        }
    }

    /// Replaces the currently selected or active search match and advances to the next.
    pub fn replace_current_match(&mut self) -> bool {
        if self.active_doc().read_only {
            self.set_error(String::from("Cannot replace in a read-only document."));
            return false;
        }
        if self.find_query.is_empty() {
            return false;
        }
        let Ok(query) = CompiledQuery::compile(&self.find_query, self.find_options) else {
            return false;
        };
        self.refresh_search_if_needed();
        if self.search_matches.is_empty() {
            return false;
        }
        let sel = self.active_doc().buffer.selection();
        let target_idx = self
            .search_matches
            .iter()
            .position(|m| m.start == sel.start() && m.end == sel.end())
            .or(self.search_active_idx)
            .unwrap_or(0)
            .min(self.search_matches.len() - 1);
        let m = self.search_matches[target_idx];
        let repl = query.expand_replacement(&self.active_doc().buffer, m, &self.replace_text);
        let doc = self.active_doc_mut();
        let changed = doc.buffer.replace_range(m.start..m.end, &repl);
        if changed {
            doc.mark_edited(m.line);
            self.schedule_word_count_if_needed(self.active_tab);
            self.invalidate_search_cache();
            self.refresh_search_if_needed();
            self.find_next_match();
        }
        changed
    }

    /// Replaces every match in the active document and reports how many were replaced.
    pub fn replace_all_matches(&mut self) -> usize {
        if self.active_doc().read_only {
            self.set_error(String::from("Cannot replace in a read-only document."));
            return 0;
        }
        if self.find_query.is_empty() {
            return 0;
        }
        let Ok(query) = CompiledQuery::compile(&self.find_query, self.find_options) else {
            return 0;
        };
        let (matches, _) = query.find_all(&self.active_doc().buffer);
        if matches.is_empty() {
            return 0;
        }
        let mut count = 0usize;
        let first_line = matches[0].line;
        for m in matches.iter().rev() {
            let repl = query.expand_replacement(&self.active_doc().buffer, *m, &self.replace_text);
            if self
                .active_doc_mut()
                .buffer
                .replace_range(m.start..m.end, &repl)
            {
                count += 1;
            }
        }
        if count > 0 {
            self.active_doc_mut().mark_edited(first_line);
            self.schedule_word_count_if_needed(self.active_tab);
            self.invalidate_search_cache();
            self.refresh_search_if_needed();
            self.set_info(format!(
                "Replaced {count} {}.",
                if count == 1 { "match" } else { "matches" }
            ));
        }
        count
    }

    /// Jumps to the next search match at or after the caret.
    pub fn find_next_match(&mut self) -> bool {
        self.refresh_search_if_needed();
        if self.search_matches.is_empty() {
            self.search_active_idx = None;
            return false;
        }
        let after = self.active_doc().buffer.selection().end();
        let idx = self
            .search_matches
            .iter()
            .position(|m| m.start >= after)
            .unwrap_or(0);
        self.select_match_at(idx);
        true
    }

    /// Jumps to the previous search match before the caret.
    pub fn find_prev_match(&mut self) -> bool {
        self.refresh_search_if_needed();
        if self.search_matches.is_empty() {
            self.search_active_idx = None;
            return false;
        }
        let before = self.active_doc().buffer.selection().start();
        let idx = self
            .search_matches
            .iter()
            .rposition(|m| m.start < before)
            .unwrap_or(self.search_matches.len() - 1);
        self.select_match_at(idx);
        true
    }

    fn select_match_at(&mut self, idx: usize) {
        if let Some(m) = self.search_matches.get(idx).copied() {
            self.search_active_idx = Some(idx);
            let doc = self.active_doc_mut();
            doc.buffer.set_cursor(m.start, false);
            doc.buffer.set_cursor(m.end, true);
            self.ensure_cursor_visible();
        }
    }

    fn clear_rendered_rows(&mut self) {
        self.rendered_rows.clear();
        self.rendered_rows_key = None;
    }

    fn invalidate_search_cache(&mut self) {
        self.search_doc_rev = u64::MAX;
        self.search_pending_gen = None;
        self.clear_rendered_rows();
    }

    fn refresh_search_if_needed(&mut self) {
        let doc_id = self.active_doc().id;
        let doc_rev = self.active_doc().edit_revision;
        let same = self.search_doc_id == doc_id
            && self.search_doc_rev == doc_rev
            && self.search_last_query == self.find_query
            && self.search_last_opts == self.find_options;
        if same {
            return;
        }
        self.search_doc_id = doc_id;
        self.search_doc_rev = doc_rev;
        self.search_last_query = self.find_query.clone();
        self.search_last_opts = self.find_options;
        self.search_active_idx = None;

        if self.find_query.is_empty() {
            self.search_matches.clear();
            self.search_truncated = false;
            self.search_error = None;
            self.search_pending_gen = None;
            return;
        }

        if self.active_doc().buffer.len_bytes() > ASYNC_SEARCH_THRESHOLD {
            let snap = self.active_doc().buffer.clone();
            let search_gen =
                self.search_worker
                    .submit(self.find_query.clone(), self.find_options, snap);
            self.search_pending_gen = Some(search_gen);
            return;
        }

        self.search_pending_gen = None;
        match CompiledQuery::compile(&self.find_query, self.find_options) {
            Ok(q) => {
                let (matches, truncated) = q.find_all(&self.active_doc().buffer);
                self.search_matches = matches;
                self.search_truncated = truncated;
                self.search_error = None;
            }
            Err(err) => {
                self.search_matches.clear();
                self.search_truncated = false;
                self.search_error = Some(err);
            }
        }
    }

    fn poll_background_workers(&mut self) {
        if let Some(res) = self.search_worker.poll()
            && self.search_pending_gen == Some(res.generation)
        {
            self.apply_search_results(res);
        }

        for outcome in self.io_worker.drain_done() {
            match outcome {
                IoOutcome::Loaded {
                    doc_id,
                    path,
                    read_only,
                    result,
                } => match result {
                    Ok(loaded) => {
                        if let Some(idx) = self.docs.iter().position(|d| d.id == doc_id) {
                            let pending_ln = self.docs[idx].pending_goto_line.take();
                            self.docs[idx].apply_loaded(loaded, read_only);
                            if let Some(ln) = pending_ln {
                                self.docs[idx].goto_line_col(ln, 1);
                            }
                            self.config.record_recent(&path);
                            self.persist_config();
                            self.submit_word_count_now(idx);
                            if idx == self.active_tab {
                                self.invalidate_search_cache();
                                if pending_ln.is_some() {
                                    self.ensure_cursor_visible();
                                }
                            }
                        }
                    }
                    Err(err) => {
                        self.force_close_tab_by_id(doc_id);
                        self.set_error(err);
                    }
                },
                IoOutcome::Saved {
                    doc_id,
                    path,
                    saved_rev,
                    result,
                } => match result {
                    Ok(stamp) => {
                        if let Some(idx) = self.docs.iter().position(|d| d.id == doc_id) {
                            self.docs[idx].mark_saved(path.clone(), stamp, saved_rev);
                            if !self.docs[idx].dirty
                                && let Some(rec) = self.docs[idx].recovery_path.take()
                            {
                                remove_recovery_snapshot(&rec);
                            }
                            self.config.record_recent(&path);
                            self.persist_config();
                            self.set_info(format!("Saved '{}'.", basename(&path)));
                        }
                    }
                    Err(err) => {
                        if let Some(idx) = self.docs.iter().position(|d| d.id == doc_id) {
                            self.docs[idx].saving = false;
                        }
                        self.set_error(err);
                    }
                },
                IoOutcome::WordCounted {
                    doc_id,
                    revision,
                    words,
                } => {
                    if let Some(doc) = self.docs.iter_mut().find(|d| d.id == doc_id)
                        && doc.edit_revision == revision
                    {
                        doc.word_count = words;
                        doc.word_count_stale = false;
                        doc.word_count_rev = revision;
                        doc.word_count_dirty_at = None;
                    }
                }
                IoOutcome::RecoverySaved {
                    doc_id,
                    revision,
                    result,
                } => {
                    if let Ok(path) = result {
                        if let Some(doc) = self.docs.iter_mut().find(|d| d.id == doc_id) {
                            if doc.dirty {
                                doc.recovery_path = Some(path);
                                if doc.edit_revision == revision {
                                    doc.recovery_revision = revision;
                                }
                            } else {
                                remove_recovery_snapshot(&path);
                            }
                        } else {
                            remove_recovery_snapshot(&path);
                        }
                    }
                }
            }
        }
    }

    fn apply_search_results(&mut self, res: SearchResults) {
        self.search_pending_gen = None;
        self.search_matches = res.matches;
        self.search_truncated = res.truncated;
        self.search_error = res.error;
    }

    fn schedule_word_count_if_needed(&mut self, idx: usize) {
        let now = self.last_elapsed;
        let Some(doc) = self.docs.get_mut(idx) else {
            return;
        };
        if doc.word_count_stale && doc.buffer.len_bytes() > SYNC_WORD_COUNT_LIMIT {
            doc.word_count_dirty_at = Some(now);
        }
    }

    fn submit_word_count_now(&mut self, idx: usize) {
        let Some(doc) = self.docs.get_mut(idx) else {
            return;
        };
        if doc.word_count_stale && doc.buffer.len_bytes() > SYNC_WORD_COUNT_LIMIT {
            doc.word_count_dirty_at = None;
            self.io_worker.submit(IoTask::WordCount {
                doc_id: doc.id,
                revision: doc.edit_revision,
                buffer: doc.buffer.clone(),
            });
        }
    }

    fn pump_debounced_word_counts(&mut self, now: Duration) {
        const DEBOUNCE: Duration = Duration::from_millis(400);
        for doc in &mut self.docs {
            if doc.word_count_stale
                && doc.buffer.len_bytes() > SYNC_WORD_COUNT_LIMIT
                && let Some(dirty_at) = doc.word_count_dirty_at
                && now.saturating_sub(dirty_at) >= DEBOUNCE
            {
                doc.word_count_dirty_at = None;
                self.io_worker.submit(IoTask::WordCount {
                    doc_id: doc.id,
                    revision: doc.edit_revision,
                    buffer: doc.buffer.clone(),
                });
            }
        }
    }

    fn persist_config(&self) {
        if let Some(ref path) = self.config_path {
            let _ = self.config.save_file(path);
        }
    }

    fn set_error(&mut self, text: String) {
        self.notice = Some(NoticeBanner {
            text,
            is_error: true,
        });
    }

    fn set_info(&mut self, text: String) {
        self.notice = Some(NoticeBanner {
            text,
            is_error: false,
        });
    }

    fn ensure_cursor_visible(&mut self) {
        let line_h = self.last_line_h.max(16.0);
        let vp_h = self.last_canvas_rect.h.max(line_h * 2.0);
        let vp_w = (self.last_canvas_rect.w - self.last_gutter_w - SCROLLBAR_W - 16.0).max(80.0);
        let char_w = self.last_char_w.max(6.0);
        let soft_wrap = self.config.soft_wrap;
        let tab_w = self.config.tab_width.max(1);
        let wrap_cols = ((vp_w / char_w) as usize).max(12);

        let doc = self.active_doc_mut();
        let pos = doc.buffer.cursor_pos();
        let cursor_vrow = if soft_wrap {
            cursor_visual_row(&doc.buffer, pos.line, doc.buffer.cursor(), wrap_cols, tab_w)
        } else {
            pos.line
        };
        let cursor_y = cursor_vrow as f32 * line_h;
        if cursor_y < doc.scroll_y {
            doc.scroll_y = cursor_y;
        } else if cursor_y + line_h > doc.scroll_y + vp_h {
            doc.scroll_y = (cursor_y + line_h - vp_h).max(0.0);
        }

        if !soft_wrap {
            let cursor_x = pos.column as f32 * char_w;
            if cursor_x < doc.scroll_x {
                doc.scroll_x = (cursor_x - char_w * 4.0).max(0.0);
            } else if cursor_x + char_w * 2.0 > doc.scroll_x + vp_w {
                doc.scroll_x = (cursor_x + char_w * 4.0 - vp_w).max(0.0);
            }
        } else {
            doc.scroll_x = 0.0;
        }
    }

    fn handle_global_shortcuts(&mut self, ui: &mut Ui<'_>) {
        if self.dialog != ActiveDialog::None {
            return;
        }
        let keys = ui.input().keys.clone();
        for kev in keys {
            if !matches!(kev.action, KeyAction::Pressed | KeyAction::Repeated) {
                continue;
            }
            let mods = kev.modifiers;
            if mods.ctrl && !mods.alt {
                match kev.code {
                    KEY_N | KEY_T => {
                        self.new_tab(false);
                    }
                    KEY_O => {
                        let initial = self
                            .active_doc()
                            .path
                            .as_deref()
                            .and_then(|p| p.rsplit_once('/').map(|(dir, _)| String::from(dir)))
                            .unwrap_or_else(|| {
                                fe_ulib::env::var("HOME").unwrap_or_else(|_| String::from("/"))
                            });
                        self.dialog = ActiveDialog::OpenFile {
                            path_input: initial,
                        };
                    }
                    KEY_S => {
                        if mods.shift {
                            self.save_active_as();
                        } else {
                            self.save_active();
                        }
                    }
                    KEY_W => {
                        let idx = self.active_tab;
                        self.request_close_tab(idx);
                    }
                    KEY_F => {
                        self.find_open = true;
                        self.find_focus_requested = true;
                        let sel = self.active_doc().buffer.copy_selected();
                        if !sel.is_empty() && !sel.contains('\n') && sel.len() <= 120 {
                            self.find_query = sel;
                        }
                        self.refresh_search_if_needed();
                    }
                    KEY_H => {
                        self.find_open = true;
                        self.replace_open = true;
                        self.find_focus_requested = true;
                        self.refresh_search_if_needed();
                    }
                    KEY_G => {
                        self.goto_open = true;
                        self.goto_focus_requested = true;
                        self.goto_input.clear();
                    }
                    KEY_EQUAL => {
                        self.adjust_zoom(1);
                    }
                    KEY_MINUS => {
                        self.adjust_zoom(-1);
                    }
                    KEY_0 => {
                        self.reset_zoom();
                    }
                    KEY_TAB if self.docs.len() > 1 => {
                        if mods.shift {
                            self.active_tab = if self.active_tab == 0 {
                                self.docs.len() - 1
                            } else {
                                self.active_tab - 1
                            };
                        } else {
                            self.active_tab = (self.active_tab + 1) % self.docs.len();
                        }
                        self.invalidate_search_cache();
                    }
                    _ => {}
                }
            } else if mods.alt && !mods.ctrl && kev.code == KEY_Z {
                self.toggle_soft_wrap();
            } else if !mods.ctrl && !mods.alt {
                match kev.code {
                    KEY_F3 => {
                        if self.find_open {
                            if mods.shift {
                                self.find_prev_match();
                            } else {
                                self.find_next_match();
                            }
                        }
                    }
                    KEY_ESC => {
                        if self.popup != ActivePopup::None {
                            self.popup = ActivePopup::None;
                            self.refocus_canvas_requested = true;
                        } else if self.goto_open {
                            self.goto_open = false;
                            self.refocus_canvas_requested = true;
                        } else if self.find_open {
                            self.find_open = false;
                            self.replace_open = false;
                            self.refocus_canvas_requested = true;
                        }
                    }
                    _ => {}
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
        let btn_h = 28.0;
        let btn_y = rect.y + (rect.h - btn_h) * 0.5;
        let mut x = rect.x + pad;

        let can_undo = !self.active_doc().read_only && self.active_doc().buffer.can_undo();
        let can_redo = !self.active_doc().read_only && self.active_doc().buffer.can_redo();
        let can_save = !self.active_doc().read_only;

        let icon_buttons: [(&str, &str, bool); 8] = [
            ("plus", "New Tab", true),
            ("folder", "Open File", true),
            ("save", "Save File", can_save),
            ("undo", "Undo", can_undo),
            ("redo", "Redo", can_redo),
            ("search", "Find", true),
            ("edit", "Find & Replace", true),
            ("arrow-right", "Go to Line", true),
        ];

        for (i, (icon, label, enabled)) in icon_buttons.iter().enumerate() {
            if i == 3 || i == 5 {
                ui.painter()
                    .vline(x + 2.0, btn_y + 4.0, btn_h - 8.0, colors.line);
                x += 8.0;
            }
            let r = RectF::new(x, btn_y, btn_h, btn_h);
            let id = ui.make_id(("te_tb_btn", i));
            let resp = ui.interact(id, r, *enabled);
            ui.record_widget(id, "icon_button", *label, r);
            if resp.hovered && *enabled {
                ui.set_pointer(PointerShape::Hand);
                ui.painter()
                    .fill_round_rect(r, metrics.radius_small, colors.hover);
            }
            let active = (i == 5 && self.find_open && !self.replace_open)
                || (i == 6 && self.find_open && self.replace_open)
                || (i == 7 && self.goto_open);
            if active {
                ui.painter()
                    .fill_round_rect(r, metrics.radius_small, colors.accent_soft);
            }
            let ic = if !*enabled {
                colors.text3
            } else if active {
                colors.accent_text
            } else {
                colors.text
            };
            ui.painter()
                .icon(*icon, RectF::new(r.x + 6.0, r.y + 6.0, 16.0, 16.0), ic);
            if resp.clicked && *enabled {
                match i {
                    0 => {
                        self.new_tab(false);
                    }
                    1 => {
                        let dir = self
                            .active_doc()
                            .path
                            .as_deref()
                            .and_then(|p| p.rsplit_once('/').map(|(d, _)| String::from(d)))
                            .unwrap_or_else(|| {
                                fe_ulib::env::var("HOME").unwrap_or_else(|_| String::from("/"))
                            });
                        self.dialog = ActiveDialog::OpenFile { path_input: dir };
                    }
                    2 => self.save_active(),
                    3 => {
                        if self.active_doc_mut().buffer.undo() {
                            self.active_doc_mut().mark_edited(0);
                            self.schedule_word_count_if_needed(self.active_tab);
                            self.invalidate_search_cache();
                        }
                    }
                    4 => {
                        if self.active_doc_mut().buffer.redo() {
                            self.active_doc_mut().mark_edited(0);
                            self.schedule_word_count_if_needed(self.active_tab);
                            self.invalidate_search_cache();
                        }
                    }
                    5 => {
                        self.find_open = !self.find_open || self.replace_open;
                        self.replace_open = false;
                        self.find_focus_requested = self.find_open;
                    }
                    6 => {
                        self.find_open = true;
                        self.replace_open = !self.replace_open;
                        self.find_focus_requested = true;
                    }
                    7 => {
                        self.goto_open = !self.goto_open;
                        self.goto_focus_requested = self.goto_open;
                        let cur_ln = self.active_doc().buffer.cursor_pos().line + 1;
                        self.goto_input = format!("{cur_ln}");
                    }
                    _ => {}
                }
            }
            x += btn_h + 3.0;
        }

        // Right-side compact toggle pills: Wrap, Spaces, RO, Zoom -/+, Recent.
        let mut rx = rect.right() - pad;

        let recent_w = 66.0;
        rx -= recent_w;
        let recent_r = RectF::new(rx, btn_y, recent_w, btn_h);
        if self.draw_pill_button(
            ui,
            "te_recent_btn",
            "Recent",
            recent_r,
            self.popup == ActivePopup::RecentFiles,
            fonts.caption,
        ) {
            self.popup = if self.popup == ActivePopup::RecentFiles {
                ActivePopup::None
            } else {
                ActivePopup::RecentFiles
            };
        }
        rx -= 6.0;

        let zoom_plus_r = RectF::new(rx - 26.0, btn_y, 26.0, btn_h);
        rx -= 28.0;
        if self.draw_pill_button(ui, "te_zoom_in", "+", zoom_plus_r, false, fonts.strong) {
            self.adjust_zoom(1);
        }
        let zoom_minus_r = RectF::new(rx - 26.0, btn_y, 26.0, btn_h);
        rx -= 32.0;
        if self.draw_pill_button(ui, "te_zoom_out", "-", zoom_minus_r, false, fonts.strong) {
            self.adjust_zoom(-1);
        }

        let ro_active = self.active_doc().read_only;
        let ro_w = 38.0;
        rx -= ro_w;
        let ro_r = RectF::new(rx, btn_y, ro_w, btn_h);
        if self.draw_pill_button(ui, "te_ro_btn", "RO", ro_r, ro_active, fonts.caption) {
            self.active_doc_mut().read_only = !ro_active;
        }
        rx -= 4.0;

        let ws_w = 60.0;
        rx -= ws_w;
        let ws_r = RectF::new(rx, btn_y, ws_w, btn_h);
        if self.draw_pill_button(
            ui,
            "te_ws_btn",
            "Spaces",
            ws_r,
            self.config.show_whitespace,
            fonts.caption,
        ) {
            self.toggle_show_whitespace();
        }
        rx -= 4.0;

        let wrap_w = 50.0;
        rx -= wrap_w;
        let wrap_r = RectF::new(rx, btn_y, wrap_w, btn_h);
        if self.draw_pill_button(
            ui,
            "te_wrap_btn",
            "Wrap",
            wrap_r,
            self.config.soft_wrap,
            fonts.caption,
        ) {
            self.toggle_soft_wrap();
        }
    }

    fn draw_pill_button(
        &self,
        ui: &mut Ui<'_>,
        id_key: &str,
        label: &str,
        rect: RectF,
        active: bool,
        style: TextStyle,
    ) -> bool {
        let colors = *ui.colors();
        let metrics = *ui.metrics();
        let id = ui.make_id(id_key);
        let resp = ui.interact(id, rect, true);
        ui.record_widget(id, "button", label, rect);
        if active {
            ui.painter()
                .fill_round_rect(rect, metrics.radius_small, colors.accent_soft);
            ui.painter()
                .stroke_round_rect(rect, metrics.radius_small, 1.0, colors.accent);
        } else if resp.hovered {
            ui.painter()
                .fill_round_rect(rect, metrics.radius_small, colors.hover);
        } else {
            ui.painter()
                .fill_round_rect(rect, metrics.radius_small, colors.surface);
            ui.painter()
                .stroke_round_rect(rect, metrics.radius_small, 1.0, colors.line);
        }
        if resp.hovered {
            ui.set_pointer(PointerShape::Hand);
        }
        let mut st = style;
        st.color = if active {
            colors.accent_text.premultiplied()
        } else {
            colors.text.premultiplied()
        };
        let sz = ui.measure_text(label, st);
        let tx = rect.x + ((rect.w - sz.w) * 0.5).max(3.0);
        let ty = rect.y + ((rect.h - sz.h) * 0.5).max(2.0);
        ui.painter().text(Point::new(tx, ty), label, st);
        resp.clicked
    }

    fn draw_tab_bar(&mut self, ui: &mut Ui<'_>, rect: RectF) {
        let colors = *ui.colors();
        let metrics = *ui.metrics();
        let fonts = *ui.fonts();

        ui.painter().fill_rect(rect, colors.surface2);
        ui.painter()
            .hline(rect.x, rect.bottom() - 1.0, rect.w, colors.line);

        let count = self.docs.len().max(1);
        let plus_w = 28.0;
        let avail_w = (rect.w - plus_w - 12.0).max(120.0);
        let tab_w = (avail_w / count as f32).clamp(110.0, 210.0);
        let mut x = rect.x + 6.0;
        let mut switch_to: Option<usize> = None;
        let mut close_idx: Option<usize> = None;

        for idx in 0..self.docs.len() {
            if x + 60.0 > rect.right() - plus_w {
                break;
            }
            let is_active = idx == self.active_tab;
            let doc = &self.docs[idx];
            let tab_r = RectF::new(x, rect.y + 4.0, tab_w - 4.0, rect.h - 4.0);
            let close_r = RectF::new(tab_r.right() - 22.0, tab_r.y + 6.0, 18.0, 18.0);
            let close_id = ui.make_id(("te_tab_close", doc.id));
            let close_resp = ui.interact(close_id, close_r, true);
            ui.record_widget(
                close_id,
                "icon_button",
                format!("Close {}", doc.title),
                close_r,
            );

            let tab_id = ui.make_id(("te_tab", doc.id));
            let tab_resp = ui.interact(tab_id, tab_r, true);
            ui.record_widget(tab_id, "tab", doc.title.clone(), tab_r);

            if is_active {
                ui.painter()
                    .fill_round_rect(tab_r, metrics.radius_small, colors.surface);
                ui.painter()
                    .hline(tab_r.x + 2.0, tab_r.y, tab_r.w - 4.0, colors.accent);
            } else if tab_resp.hovered {
                ui.painter()
                    .fill_round_rect(tab_r, metrics.radius_small, colors.hover);
            }
            if tab_resp.hovered || close_resp.hovered {
                ui.set_pointer(PointerShape::Hand);
            }

            // Tab icon or dirty dot.
            let mut label_x = tab_r.x + 8.0;
            if doc.dirty {
                ui.painter().fill_circle(
                    Point::new(label_x + 4.0, tab_r.y + tab_r.h * 0.5),
                    3.5,
                    colors.accent,
                );
                label_x += 12.0;
            } else if doc.read_only {
                ui.painter().icon(
                    "lock",
                    RectF::new(label_x, tab_r.y + 7.0, 14.0, 14.0),
                    colors.text3,
                );
                label_x += 17.0;
            }

            let mut st = if is_active { fonts.strong } else { fonts.body };
            st.color = if is_active {
                colors.text.premultiplied()
            } else {
                colors.text2.premultiplied()
            };
            let max_label_w = (close_r.x - label_x - 4.0).max(24.0);
            let shown_title = truncate_to_width(ui, &doc.title, st, max_label_w);
            let ty = tab_r.y + ((tab_r.h - ui.measure_text(&shown_title, st).h) * 0.5).max(3.0);
            ui.painter().text(Point::new(label_x, ty), shown_title, st);

            if close_resp.hovered {
                ui.painter()
                    .fill_round_rect(close_r, metrics.radius_small, colors.hover);
            }
            ui.painter().icon(
                "close",
                RectF::new(close_r.x + 3.0, close_r.y + 3.0, 12.0, 12.0),
                if close_resp.hovered {
                    colors.text
                } else {
                    colors.text3
                },
            );

            if close_resp.clicked {
                close_idx = Some(idx);
            } else if tab_resp.clicked {
                switch_to = Some(idx);
            }
            x += tab_w;
        }

        // Trailing "+" button for adding a new tab.
        let plus_r = RectF::new(
            (x + 2.0).min(rect.right() - plus_w - 4.0),
            rect.y + 5.0,
            24.0,
            24.0,
        );
        let plus_id = ui.make_id("te_tab_add");
        let plus_resp = ui.interact(plus_id, plus_r, true);
        ui.record_widget(plus_id, "icon_button", "Add Tab", plus_r);
        if plus_resp.hovered {
            ui.set_pointer(PointerShape::Hand);
            ui.painter()
                .fill_round_rect(plus_r, metrics.radius_small, colors.hover);
        }
        ui.painter().icon(
            "plus",
            RectF::new(plus_r.x + 5.0, plus_r.y + 5.0, 14.0, 14.0),
            colors.text2,
        );
        if plus_resp.clicked {
            self.new_tab(false);
        }

        if let Some(idx) = close_idx {
            self.request_close_tab(idx);
        } else if let Some(idx) = switch_to
            && idx < self.docs.len()
            && idx != self.active_tab
        {
            self.active_tab = idx;
            self.invalidate_search_cache();
        }
    }

    fn draw_banners(&mut self, ui: &mut Ui<'_>, top_y: f32, width: f32) -> f32 {
        let colors = *ui.colors();
        let fonts = *ui.fonts();
        let mut y = top_y;

        // 1. Crash recovery banner.
        if !self.pending_recovery.is_empty() {
            let r = RectF::new(0.0, y, width, BANNER_H);
            ui.painter().fill_rect(r, colors.warn_soft);
            ui.painter().hline(r.x, r.bottom() - 1.0, r.w, colors.line);
            let n = self.pending_recovery.len();
            let msg = format!(
                "Unsaved work from an earlier session was found ({n} {}).",
                if n == 1 { "file" } else { "files" }
            );
            let mut st = fonts.body;
            st.color = colors.warn_text.premultiplied();
            ui.painter().text(Point::new(12.0, y + 9.0), msg, st);

            let disc_r = RectF::new(width - 84.0, y + 5.0, 74.0, 26.0);
            let rec_r = RectF::new(width - 178.0, y + 5.0, 88.0, 26.0);
            if self.draw_pill_button(ui, "te_recover_btn", "Recover", rec_r, true, fonts.caption) {
                self.recover_all_pending();
            }
            if self.draw_pill_button(
                ui,
                "te_discard_rec",
                "Discard",
                disc_r,
                false,
                fonts.caption,
            ) {
                self.discard_all_recovery();
            }
            y += BANNER_H;
        }

        // 2. External file modification banner.
        if self.active_doc().external_change {
            let r = RectF::new(0.0, y, width, BANNER_H);
            ui.painter().fill_rect(r, colors.warn_soft);
            ui.painter().hline(r.x, r.bottom() - 1.0, r.w, colors.line);
            let msg = format!(
                "'{}' changed on disk outside textedit.",
                self.active_doc().title
            );
            let mut st = fonts.body;
            st.color = colors.warn_text.premultiplied();
            ui.painter().text(Point::new(12.0, y + 9.0), msg, st);

            let keep_r = RectF::new(width - 96.0, y + 5.0, 86.0, 26.0);
            let reload_r = RectF::new(width - 178.0, y + 5.0, 76.0, 26.0);
            if self.draw_pill_button(
                ui,
                "te_reload_disk",
                "Reload",
                reload_r,
                true,
                fonts.caption,
            ) && let Some(path) = self.active_doc().path.clone()
            {
                let ro = self.active_doc().read_only;
                match load_file(&path) {
                    Ok(loaded) => {
                        self.active_doc_mut().apply_loaded(loaded, ro);
                        self.submit_word_count_now(self.active_tab);
                        self.invalidate_search_cache();
                        self.set_info(format!("Reloaded '{}'.", basename(&path)));
                    }
                    Err(e) => self.set_error(e),
                }
            }
            if self.draw_pill_button(
                ui,
                "te_keep_mine",
                "Keep Mine",
                keep_r,
                false,
                fonts.caption,
            ) {
                let path_opt = self.active_doc().path.clone();
                let stamp = path_opt.as_deref().and_then(crate::storage::stat_disk);
                let doc = self.active_doc_mut();
                doc.external_change = false;
                if let Some(s) = stamp {
                    doc.disk_stamp = Some(s);
                }
            }
            y += BANNER_H;
        }

        // 3. Error / Info notice banner.
        if let Some(banner) = self.notice.clone() {
            let r = RectF::new(0.0, y, width, BANNER_H);
            let bg = if banner.is_error {
                colors.danger_soft
            } else {
                colors.info_soft
            };
            let fg = if banner.is_error {
                colors.danger_text
            } else {
                colors.info_text
            };
            ui.painter().fill_rect(r, bg);
            ui.painter().hline(r.x, r.bottom() - 1.0, r.w, colors.line);
            let mut st = fonts.body;
            st.color = fg.premultiplied();
            let shown = truncate_to_width(ui, &banner.text, st, (width - 108.0).max(80.0));
            ui.painter().text(Point::new(12.0, y + 9.0), shown, st);

            let dis_r = RectF::new(width - 84.0, y + 5.0, 74.0, 26.0);
            if self.draw_pill_button(
                ui,
                "te_dismiss_notice",
                "Dismiss",
                dis_r,
                false,
                fonts.caption,
            ) {
                self.notice = None;
            }
            y += BANNER_H;
        }

        y
    }

    fn draw_find_replace_bar(&mut self, ui: &mut Ui<'_>, top_y: f32, width: f32) -> f32 {
        if !self.find_open {
            return top_y;
        }
        let colors = *ui.colors();
        let fonts = *ui.fonts();
        let rows = if self.replace_open { 2.0 } else { 1.0 };
        let bar_h = FIND_ROW_H * rows;
        let bar_r = RectF::new(0.0, top_y, width, bar_h);
        ui.painter().fill_rect(bar_r, colors.surface2);
        ui.painter()
            .hline(bar_r.x, bar_r.bottom() - 1.0, bar_r.w, colors.line);

        let pad = 8.0;
        let input_w = (width * 0.34).clamp(160.0, 320.0);
        let row1_y = top_y + 5.0;

        // Find input field.
        let mut trigger_next = false;
        let mut trigger_prev = false;
        let prev_query = self.find_query.clone();
        let find_rect = RectF::new(pad, row1_y, input_w, 28.0);
        ui.with_rect(find_rect, StackLayout::row(0.0), |ui| {
            let fid = ui.make_id(("text_field", "Find"));
            if self.find_focus_requested {
                ui.request_focus(fid);
                self.find_focus_requested = false;
            }
            let opts = TextFieldOptions {
                placeholder: "Find...",
                ..TextFieldOptions::default()
            };
            let _ = ui.text_field_with("Find", &mut self.find_query, &opts);
            if ui.is_focused(fid) && ui.key_pressed(KEY_ENTER) {
                if ui.input().modifiers.shift {
                    trigger_prev = true;
                } else {
                    trigger_next = true;
                }
            }
        });
        if self.find_query != prev_query {
            self.invalidate_search_cache();
        }

        let mut x = pad + input_w + 6.0;
        // Option pills: Aa (case), W (whole word), .* (regex).
        let case_r = RectF::new(x, row1_y, 32.0, 28.0);
        if self.draw_pill_button(
            ui,
            "te_find_case",
            "Aa",
            case_r,
            self.find_options.case_sensitive,
            fonts.caption,
        ) {
            self.find_options.case_sensitive = !self.find_options.case_sensitive;
            self.invalidate_search_cache();
        }
        x += 36.0;

        let word_r = RectF::new(x, row1_y, 32.0, 28.0);
        if self.draw_pill_button(
            ui,
            "te_find_word",
            "W",
            word_r,
            self.find_options.whole_word,
            fonts.caption,
        ) {
            self.find_options.whole_word = !self.find_options.whole_word;
            self.invalidate_search_cache();
        }
        x += 36.0;

        let re_r = RectF::new(x, row1_y, 32.0, 28.0);
        if self.draw_pill_button(
            ui,
            "te_find_regex",
            ".*",
            re_r,
            self.find_options.regex,
            fonts.caption,
        ) {
            self.find_options.regex = !self.find_options.regex;
            self.invalidate_search_cache();
        }
        x += 38.0;

        let prev_r = RectF::new(x, row1_y, 44.0, 28.0);
        if self.draw_pill_button(ui, "te_find_prev", "Prev", prev_r, false, fonts.caption) {
            trigger_prev = true;
        }
        x += 48.0;

        let next_r = RectF::new(x, row1_y, 44.0, 28.0);
        if self.draw_pill_button(ui, "te_find_next", "Next", next_r, false, fonts.caption) {
            trigger_next = true;
        }
        x += 52.0;

        // Match count or regex error readout.
        self.refresh_search_if_needed();
        let (count_label, count_color) = if let Some(ref err) = self.search_error {
            (format!("Regex error: {err}"), colors.danger_text)
        } else if self.search_pending_gen.is_some() {
            (String::from("Searching..."), colors.text2)
        } else if self.find_query.is_empty() {
            (String::new(), colors.text3)
        } else {
            let total = self.search_matches.len();
            let plus = if self.search_truncated { "+" } else { "" };
            let s = match self.search_active_idx {
                Some(i) if i < total => format!("{} / {total}{plus}", i + 1),
                _ => format!(
                    "{total}{plus} {}",
                    if total == 1 { "match" } else { "matches" }
                ),
            };
            let col = if total == 0 {
                colors.warn_text
            } else {
                colors.text2
            };
            (s, col)
        };
        if !count_label.is_empty() {
            let mut st = fonts.caption;
            st.color = count_color.premultiplied();
            let max_w = (width - x - 40.0).max(60.0);
            let shown = truncate_to_width(ui, &count_label, st, max_w);
            ui.painter().text(Point::new(x, row1_y + 7.0), shown, st);
        }

        // Close button on far right.
        let close_r = RectF::new(width - 34.0, row1_y + 2.0, 24.0, 24.0);
        let close_id = ui.make_id("te_find_close");
        let close_resp = ui.interact(close_id, close_r, true);
        ui.record_widget(close_id, "icon_button", "Close Find", close_r);
        if close_resp.hovered {
            ui.set_pointer(PointerShape::Hand);
            let radius_small = ui.metrics().radius_small;
            ui.painter()
                .fill_round_rect(close_r, radius_small, colors.hover);
        }
        ui.painter().icon(
            "close",
            RectF::new(close_r.x + 5.0, close_r.y + 5.0, 14.0, 14.0),
            colors.text2,
        );
        if close_resp.clicked {
            self.find_open = false;
            self.replace_open = false;
        }

        // Second row: Replace input + Replace / Replace All buttons.
        if self.replace_open {
            let row2_y = top_y + FIND_ROW_H + 5.0;
            let repl_rect = RectF::new(pad, row2_y, input_w, 28.0);
            ui.with_rect(repl_rect, StackLayout::row(0.0), |ui| {
                let opts = TextFieldOptions {
                    placeholder: "Replace with...",
                    ..TextFieldOptions::default()
                };
                let _ = ui.text_field_with("Replace", &mut self.replace_text, &opts);
            });
            let mut rx = pad + input_w + 6.0;
            let r1_rect = RectF::new(rx, row2_y, 72.0, 28.0);
            if self.draw_pill_button(
                ui,
                "te_replace_one",
                "Replace",
                r1_rect,
                false,
                fonts.caption,
            ) {
                self.replace_current_match();
            }
            rx += 76.0;
            let r_all_rect = RectF::new(rx, row2_y, 88.0, 28.0);
            if self.draw_pill_button(
                ui,
                "te_replace_all",
                "Replace All",
                r_all_rect,
                false,
                fonts.caption,
            ) {
                self.replace_all_matches();
            }
        }

        if trigger_prev {
            self.find_prev_match();
        } else if trigger_next {
            self.find_next_match();
        }

        top_y + bar_h
    }

    fn draw_goto_bar(&mut self, ui: &mut Ui<'_>, top_y: f32, width: f32) -> f32 {
        if !self.goto_open {
            return top_y;
        }
        let colors = *ui.colors();
        let fonts = *ui.fonts();
        let bar_r = RectF::new(0.0, top_y, width, GOTO_BAR_H);
        ui.painter().fill_rect(bar_r, colors.surface2);
        ui.painter()
            .hline(bar_r.x, bar_r.bottom() - 1.0, bar_r.w, colors.line);

        let mut st = fonts.body;
        st.color = colors.text2.premultiplied();
        ui.painter()
            .text(Point::new(10.0, top_y + 10.0), "Go to line:", st);

        let mut commit = false;
        let inp_r = RectF::new(96.0, top_y + 5.0, 150.0, 28.0);
        ui.with_rect(inp_r, StackLayout::row(0.0), |ui| {
            let gid = ui.make_id(("text_field", "GoToLine"));
            if self.goto_focus_requested {
                ui.request_focus(gid);
                self.goto_focus_requested = false;
            }
            let opts = TextFieldOptions {
                placeholder: "line or line:col",
                ..TextFieldOptions::default()
            };
            let _ = ui.text_field_with("GoToLine", &mut self.goto_input, &opts);
            if ui.is_focused(gid) && ui.key_pressed(KEY_ENTER) {
                commit = true;
            }
        });

        let go_r = RectF::new(254.0, top_y + 5.0, 52.0, 28.0);
        if self.draw_pill_button(ui, "te_goto_ok", "Go", go_r, true, fonts.caption) {
            commit = true;
        }
        let cancel_r = RectF::new(312.0, top_y + 5.0, 64.0, 28.0);
        if self.draw_pill_button(
            ui,
            "te_goto_cancel",
            "Cancel",
            cancel_r,
            false,
            fonts.caption,
        ) {
            self.goto_open = false;
        }

        if commit {
            if let Some((ln, col)) = parse_line_col(&self.goto_input) {
                self.goto_line(ln, col);
                self.goto_open = false;
            } else {
                self.set_error(format!(
                    "Invalid line number '{}'. Use a number like 42 or 42:10.",
                    self.goto_input.trim()
                ));
            }
        }
        top_y + GOTO_BAR_H
    }

    fn draw_editor_canvas(&mut self, ui: &mut Ui<'_>, rect: RectF) {
        let colors = *ui.colors();
        let syntax_colors = ui.theme().syntax;
        let fonts = *ui.fonts();

        self.last_canvas_rect = rect;
        ui.painter().fill_rect(rect, colors.surface);

        let mut mono = fonts.mono;
        mono.size = self.config.font_size as f32;
        mono.color = syntax_colors.text.premultiplied();
        let char_w = (ui.measure_text("MMMMMMMMMM", mono).w / 10.0).max(6.0);
        let line_h = ((self.config.font_size as f32) * 1.48).max(16.0);
        self.last_char_w = char_w;
        self.last_line_h = line_h;

        let line_count = self.active_doc().buffer.line_count().max(1);
        let digits = count_digits(line_count).max(3);
        let gutter_w = if self.config.show_line_numbers {
            (digits as f32 * char_w + 20.0).max(44.0)
        } else {
            8.0
        };
        self.last_gutter_w = gutter_w;

        let text_area = RectF::new(
            rect.x + gutter_w,
            rect.y,
            (rect.w - gutter_w - SCROLLBAR_W).max(40.0),
            rect.h,
        );
        let gutter_rect = RectF::new(rect.x, rect.y, gutter_w, rect.h);
        let sb_rect = RectF::new(rect.right() - SCROLLBAR_W, rect.y, SCROLLBAR_W, rect.h);

        // Register canvas interaction for focus, clicks, drags, and keyboard input.
        let canvas_id = ui.make_id(("te_canvas", self.active_doc().id));
        let resp = ui.interact(canvas_id, text_area, true);
        ui.record_widget(
            canvas_id,
            "editor_canvas",
            self.active_doc().title.clone(),
            text_area,
        );
        if resp.hovered && self.dialog == ActiveDialog::None {
            ui.set_pointer(PointerShape::Text);
        }

        // Auto-focus editor canvas on startup or after dismissing an overlay with Esc.
        if (self.refocus_canvas_requested || ui.focused_id().is_none())
            && self.dialog == ActiveDialog::None
            && !self.find_open
            && !self.goto_open
        {
            self.refocus_canvas_requested = false;
            ui.request_focus(canvas_id);
        }

        // Handle scroll wheel over editor area.
        let ptr = ui.input().pointer;
        if rect.contains(ptr.pos.map_or(-1.0, |p| p.x), ptr.pos.map_or(-1.0, |p| p.y))
            && self.dialog == ActiveDialog::None
            && (ptr.scroll_delta.y.abs() > 0.01 || ptr.scroll_delta.x.abs() > 0.01)
        {
            let soft_wrap = self.config.soft_wrap;
            let doc = self.active_doc_mut();
            doc.scroll_y = (doc.scroll_y - ptr.scroll_delta.y * 1.5).max(0.0);
            if !soft_wrap {
                doc.scroll_x = (doc.scroll_x - ptr.scroll_delta.x * 1.5).max(0.0);
            }
        }

        let soft_wrap_now = self.config.soft_wrap;
        let tab_w_now = self.config.tab_width.max(1);
        let wrap_cols = (((text_area.w - 16.0) / char_w) as usize).max(12);
        let total_vrows = if soft_wrap_now {
            total_visual_rows(&self.active_doc().buffer, wrap_cols, tab_w_now)
        } else {
            line_count
        };
        let max_scroll_y = ((total_vrows as f32 * line_h) - text_area.h + line_h * 2.0).max(0.0);
        {
            let doc = self.active_doc_mut();
            doc.scroll_y = doc.scroll_y.clamp(0.0, max_scroll_y);
            if soft_wrap_now {
                doc.scroll_x = 0.0;
            }
        }

        // Handle pointer click & drag selection inside text_area (disabled while loading).
        if self.dialog == ActiveDialog::None && !self.active_doc().loading {
            if resp.hovered
                && ptr.just_pressed == Some(PointerButton::Primary)
                && let Some(pos) = ptr.pos
            {
                ui.request_focus(canvas_id);
                self.popup = ActivePopup::None;
                let byte_off = self.point_to_byte(pos, text_area, char_w, line_h, wrap_cols);
                if ptr.clicks >= 3 {
                    self.active_doc_mut().buffer.select_line_at(byte_off);
                } else if ptr.clicks == 2 || resp.double_clicked {
                    self.active_doc_mut().buffer.select_word_at(byte_off);
                } else {
                    let extend = ui.input().modifiers.shift;
                    self.active_doc_mut().buffer.set_cursor(byte_off, extend);
                    self.editor_dragging = true;
                }
            }
            if self.editor_dragging {
                if ptr.primary_down
                    && let Some(pos) = ptr.pos
                {
                    let byte_off = self.point_to_byte(pos, text_area, char_w, line_h, wrap_cols);
                    self.active_doc_mut().buffer.set_cursor(byte_off, true);
                } else {
                    self.editor_dragging = false;
                }
            }
        } else {
            self.editor_dragging = false;
        }

        // Handle async clipboard delivery if we requested paste (bound to the originating tab).
        if let Some((target_doc_id, requested_at)) = self.pending_clipboard_paste {
            if let Some(clip) = ui.input().clipboard_received.clone() {
                self.pending_clipboard_paste = None;
                self.local_clipboard = clip.clone();
                self.paste_into_doc_id(target_doc_id, &clip);
            } else if self.last_elapsed.saturating_sub(requested_at) >= Duration::from_millis(250) {
                self.pending_clipboard_paste = None;
                let fallback = self.local_clipboard.clone();
                if !fallback.is_empty() {
                    self.paste_into_doc_id(target_doc_id, &fallback);
                }
            }
        }

        // Handle keyboard input when editor canvas is focused.
        let canvas_focused = ui.is_focused(canvas_id) && self.dialog == ActiveDialog::None;
        if canvas_focused {
            self.handle_editor_keyboard(ui);
        }

        // Draw gutter background and divider.
        if self.config.show_line_numbers {
            ui.painter().fill_rect(gutter_rect, colors.surface2);
            ui.painter().vline(
                gutter_rect.right() - 1.0,
                gutter_rect.y,
                gutter_rect.h,
                colors.line,
            );
        }

        // Loading overlay if a huge file is being read on the background thread.
        if self.active_doc().loading {
            self.clear_rendered_rows();
            ui.with_rect(
                RectF::new(
                    text_area.x + 24.0,
                    text_area.y + 60.0,
                    (text_area.w - 48.0).max(200.0),
                    160.0,
                ),
                StackLayout::column(8.0),
                |ui| {
                    ui.empty_state(
                        "file-text",
                        "Opening file...",
                        "Loading document contents in the background.",
                    );
                },
            );
            return;
        }

        // Precompute active cursor, selection, bracket match, and visible line range.
        let cursor_pos = self.active_doc().buffer.cursor_pos();
        let selection = self.active_doc().buffer.selection();
        let bracket_pair = self.active_doc().matching_bracket();
        let scroll_y = self.active_doc().scroll_y;
        let scroll_x = self.active_doc().scroll_x;
        let soft_wrap = self.config.soft_wrap;
        let show_ws = self.config.show_whitespace;
        let tab_w = self.config.tab_width.max(1);

        let first_vrow = (scroll_y / line_h) as usize;
        let (first_line, skip_subrows) = if soft_wrap {
            visual_row_to_logical(&self.active_doc().buffer, first_vrow, wrap_cols, tab_w)
        } else {
            (first_vrow.min(line_count.saturating_sub(1)), 0)
        };
        let visible_rows = ((text_area.h / line_h) as usize) + 3;
        let last_line = (first_line + visible_rows).min(line_count);

        // Advance syntax cache to first_line lazily.
        let mut line_state = {
            let doc = self.active_doc_mut();
            doc.syntax_cache.state_at_line(&doc.buffer, first_line)
        };
        let lang = self.active_doc().language;
        let active_match_byte = self
            .search_active_idx
            .and_then(|i| self.search_matches.get(i))
            .map(|m| m.start);

        let mut draw_y = text_area.y - (scroll_y - first_vrow as f32 * line_h);
        let active_doc_id = self.active_doc().id;
        let active_edit_rev = self.active_doc().edit_revision;
        self.rendered_rows.clear();
        self.rendered_rows_key = Some(RenderedRowsKey {
            doc_id: active_doc_id,
            edit_revision: active_edit_rev,
            soft_wrap,
            wrap_cols,
            tab_w,
            scroll_y_bits: scroll_y.to_bits(),
        });
        let pad_x = 8.0;

        let viewport_start_byte = self
            .active_doc()
            .buffer
            .line_range(first_line)
            .map(|r| r.start)
            .unwrap_or(0);
        let viewport_end_byte = if last_line > first_line {
            self.active_doc()
                .buffer
                .line_range(last_line - 1)
                .map(|r| r.end)
                .unwrap_or(viewport_start_byte)
        } else {
            viewport_start_byte
        };
        let viewport_chunk = self
            .active_doc()
            .buffer
            .slice_to_string(viewport_start_byte..viewport_end_byte);
        let mut raw_lines = viewport_chunk.split('\n');
        let mut abs_line_start = viewport_start_byte;

        ui.with_clip_rect(rect, |ui| {
            for line_idx in first_line..last_line {
                if draw_y > rect.bottom() + line_h {
                    break;
                }
                let raw_line = raw_lines.next().unwrap_or("");
                let line_str = raw_line.strip_suffix('\r').unwrap_or(raw_line);
                let line_range = abs_line_start..(abs_line_start + line_str.len());
                abs_line_start += raw_line.len() + 1;

                self.token_scratch.clear();
                line_state = tokenize_line(lang, line_str, line_state, &mut self.token_scratch);

                let visual_rows: Vec<(usize, usize)> = if soft_wrap {
                    wrap_line_ranges(line_str, wrap_cols, tab_w)
                } else {
                    vec![(0, line_str.len())]
                };

                let is_cur_line = line_idx == cursor_pos.line;
                let start_subrow = if line_idx == first_line {
                    skip_subrows
                } else {
                    0
                };
                for (vrow_i, &(seg_start, seg_end)) in
                    visual_rows.iter().enumerate().skip(start_subrow)
                {
                    if draw_y > rect.bottom() + line_h {
                        break;
                    }
                    self.rendered_rows.push(RenderedVisualRow {
                        line_idx,
                        seg_start,
                        seg_end,
                        abs_start: line_range.start + seg_start,
                        y: draw_y,
                    });
                    let row_rect = RectF::new(text_area.x, draw_y, text_area.w, line_h);

                    // 1. Current line highlight.
                    if is_cur_line {
                        ui.painter()
                            .fill_rect(row_rect, colors.accent_soft.with_alpha(72));
                    }

                    // 2. Line number in gutter (only on first visual row of logical line).
                    if self.config.show_line_numbers && vrow_i == 0 {
                        let num_str = format!("{}", line_idx + 1);
                        let mut num_st = mono;
                        num_st.color = if is_cur_line {
                            colors.text.premultiplied()
                        } else {
                            colors.text3.premultiplied()
                        };
                        let nw = ui.measure_text(&num_str, num_st).w;
                        let nx = (gutter_rect.right() - 10.0 - nw).max(gutter_rect.x + 2.0);
                        ui.painter()
                            .text(Point::new(nx, draw_y + 2.0), num_str, num_st);
                    }

                    let seg = &line_str[seg_start..seg_end];
                    let seg_abs_start = line_range.start + seg_start;
                    let seg_abs_end = line_range.start + seg_end;
                    let text_origin_x = text_area.x + pad_x - scroll_x;

                    // 3. Selection highlight on this visual row.
                    if !selection.is_empty()
                        && selection.end() > seg_abs_start
                        && selection.start() <= seg_abs_end
                    {
                        let s0 = selection.start().max(seg_abs_start) - seg_abs_start;
                        let s1 = selection.end().min(seg_abs_end) - seg_abs_start;
                        let x0 = text_origin_x + visual_col_of_byte(seg, s0, tab_w) as f32 * char_w;
                        let mut x1 =
                            text_origin_x + visual_col_of_byte(seg, s1, tab_w) as f32 * char_w;
                        if selection.end() > seg_abs_end && vrow_i + 1 == visual_rows.len() {
                            x1 += char_w * 0.7;
                        }
                        let sx = x0.max(text_area.x);
                        let sw = (x1.min(text_area.right()) - sx).max(0.0);
                        if sw > 0.5 {
                            ui.painter().fill_rect(
                                RectF::new(sx, draw_y, sw, line_h),
                                colors.text_selection,
                            );
                        }
                    }

                    // 4. Search match highlights on this visual row.
                    if self.find_open && !self.search_matches.is_empty() {
                        let first_m = self
                            .search_matches
                            .partition_point(|m| m.end <= seg_abs_start);
                        for m in &self.search_matches[first_m..] {
                            if m.start >= seg_abs_end {
                                break;
                            }
                            let m0 = m.start.max(seg_abs_start) - seg_abs_start;
                            let m1 = m.end.min(seg_abs_end) - seg_abs_start;
                            let x0 =
                                text_origin_x + visual_col_of_byte(seg, m0, tab_w) as f32 * char_w;
                            let x1 =
                                text_origin_x + visual_col_of_byte(seg, m1, tab_w) as f32 * char_w;
                            let mx = x0.max(text_area.x);
                            let mw = (x1.min(text_area.right()) - mx).max(2.0);
                            let is_active_m = active_match_byte == Some(m.start);
                            let mr = RectF::new(mx, draw_y + 1.0, mw, line_h - 2.0);
                            ui.painter().fill_round_rect(
                                mr,
                                2.0,
                                if is_active_m {
                                    colors.copper.with_alpha(120)
                                } else {
                                    colors.copper_soft
                                },
                            );
                            if is_active_m {
                                ui.painter().stroke_round_rect(mr, 2.0, 1.0, colors.copper);
                            }
                        }
                    }

                    // 5. Matching bracket highlights.
                    if let Some(bp) = bracket_pair {
                        for b_off in [bp.open_or_near, bp.matched] {
                            if b_off >= seg_abs_start && b_off < seg_abs_end {
                                let rel = b_off - seg_abs_start;
                                let bx = text_origin_x
                                    + visual_col_of_byte(seg, rel, tab_w) as f32 * char_w;
                                if bx + char_w >= text_area.x && bx <= text_area.right() {
                                    let br = RectF::new(bx, draw_y + 1.0, char_w, line_h - 2.0);
                                    ui.painter().fill_round_rect(br, 2.0, colors.accent_soft);
                                    ui.painter().stroke_round_rect(br, 2.0, 1.0, colors.accent);
                                }
                            }
                        }
                    }

                    // 6. Syntax-highlighted text tokens inside clipped text_area.
                    ui.with_clip_rect(text_area, |ui| {
                        draw_highlighted_segment(
                            ui,
                            seg,
                            seg_start,
                            &self.token_scratch,
                            text_origin_x,
                            draw_y + 2.0,
                            char_w,
                            tab_w,
                            show_ws,
                            mono,
                            &syntax_colors,
                            &colors,
                            text_area,
                        );
                        if show_ws && vrow_i + 1 == visual_rows.len() && line_idx + 1 < line_count {
                            let end_col = visual_col_of_byte(seg, seg.len(), tab_w);
                            let ex = text_origin_x + end_col as f32 * char_w;
                            if ex >= text_area.x && ex <= text_area.right() {
                                let mut ws_st = mono;
                                ws_st.color = colors.text3.premultiplied();
                                ui.painter().text(Point::new(ex, draw_y + 2.0), "¶", ws_st);
                            }
                        }
                    });

                    // 7. Caret on cursor row.
                    let cursor_byte = self.active_doc().buffer.cursor();
                    let caret_on_this_vrow = is_cur_line
                        && cursor_byte >= seg_abs_start
                        && (cursor_byte < seg_abs_end
                            || (cursor_byte == seg_abs_end && vrow_i + 1 == visual_rows.len()));
                    if caret_on_this_vrow {
                        let rel = cursor_byte.saturating_sub(seg_abs_start).min(seg.len());
                        let cx =
                            text_origin_x + visual_col_of_byte(seg, rel, tab_w) as f32 * char_w;
                        if cx >= text_area.x - 1.0 && cx <= text_area.right() {
                            ui.painter().fill_rect(
                                RectF::new(cx, draw_y + 1.0, 2.0, line_h - 2.0),
                                colors.accent,
                            );
                        }
                    }

                    draw_y += line_h;
                }
            }
        });

        // Draw vertical scrollbar on the right edge.
        self.draw_vertical_scrollbar(
            ui,
            sb_rect,
            max_scroll_y,
            text_area.h,
            total_vrows as f32 * line_h,
        );
    }

    fn draw_vertical_scrollbar(
        &mut self,
        ui: &mut Ui<'_>,
        sb_rect: RectF,
        max_scroll_y: f32,
        vp_h: f32,
        total_h: f32,
    ) {
        let colors = *ui.colors();
        ui.painter().fill_rect(sb_rect, colors.surface2);
        if max_scroll_y <= 1.0 || total_h <= vp_h {
            return;
        }
        let thumb_h = ((vp_h / total_h) * sb_rect.h).clamp(28.0, sb_rect.h);
        let track_span = (sb_rect.h - thumb_h).max(1.0);
        let scroll_ratio = (self.active_doc().scroll_y / max_scroll_y).clamp(0.0, 1.0);
        let thumb_y = sb_rect.y + scroll_ratio * track_span;
        let thumb_r = RectF::new(sb_rect.x + 2.0, thumb_y, sb_rect.w - 4.0, thumb_h);

        let sb_id = ui.make_id("te_vscroll");
        let resp = ui.interact(sb_id, sb_rect, false);
        let ptr = ui.input().pointer;
        if self.dialog == ActiveDialog::None
            && resp.hovered
            && ptr.just_pressed == Some(PointerButton::Primary)
            && let Some(pos) = ptr.pos
        {
            if thumb_r.contains(pos.x, pos.y) {
                self.scrollbar_dragging = true;
                self.scrollbar_drag_start_y = pos.y;
                self.scrollbar_drag_start_scroll = self.active_doc().scroll_y;
            } else {
                let ratio = ((pos.y - sb_rect.y - thumb_h * 0.5) / track_span).clamp(0.0, 1.0);
                self.active_doc_mut().scroll_y = ratio * max_scroll_y;
            }
        }
        if self.scrollbar_dragging {
            if ptr.primary_down
                && let Some(pos) = ptr.pos
            {
                let dy = pos.y - self.scrollbar_drag_start_y;
                let delta_scroll = (dy / track_span) * max_scroll_y;
                self.active_doc_mut().scroll_y =
                    (self.scrollbar_drag_start_scroll + delta_scroll).clamp(0.0, max_scroll_y);
            } else {
                self.scrollbar_dragging = false;
            }
        }

        let thumb_col = if resp.hovered || self.scrollbar_dragging {
            colors.scrollbar_thumb_hover
        } else {
            colors.scrollbar_thumb
        };
        ui.painter().fill_round_rect(thumb_r, 4.0, thumb_col);
    }

    fn paste_into_doc_id(&mut self, doc_id: u64, clip: &str) {
        if clip.is_empty() {
            return;
        }
        let Some(idx) = self.docs.iter().position(|d| d.id == doc_id) else {
            return;
        };
        if self.docs[idx].read_only || self.docs[idx].loading {
            return;
        }
        let before_line = self.docs[idx].buffer.cursor_pos().line;
        let sel_start_line = self.docs[idx]
            .buffer
            .byte_to_cursor_pos(self.docs[idx].buffer.selection().start())
            .line;
        if self.docs[idx].buffer.insert(clip) {
            let after_line = self.docs[idx].buffer.cursor_pos().line;
            self.docs[idx].mark_edited(sel_start_line.min(before_line).min(after_line));
            self.schedule_word_count_if_needed(idx);
            if idx == self.active_tab {
                self.invalidate_search_cache();
                self.ensure_cursor_visible();
            }
        }
    }

    fn point_to_byte(
        &self,
        pos: Point,
        text_area: RectF,
        char_w: f32,
        line_h: f32,
        wrap_cols: usize,
    ) -> usize {
        let doc = self.active_doc();
        let tab_w = self.config.tab_width.max(1);
        let rel_x = (pos.x - (text_area.x + 8.0) + doc.scroll_x).max(0.0);
        let target_col = ((rel_x + char_w * 0.45) / char_w) as usize;
        let expected_key = RenderedRowsKey {
            doc_id: doc.id,
            edit_revision: doc.edit_revision,
            soft_wrap: self.config.soft_wrap,
            wrap_cols,
            tab_w,
            scroll_y_bits: doc.scroll_y.to_bits(),
        };

        if !self.rendered_rows.is_empty() && self.rendered_rows_key == Some(expected_key) {
            let chosen = self
                .rendered_rows
                .iter()
                .find(|r| pos.y >= r.y && pos.y < r.y + line_h)
                .or_else(|| {
                    if pos.y < self.rendered_rows[0].y {
                        self.rendered_rows.first()
                    } else {
                        self.rendered_rows.last()
                    }
                });
            if let Some(row) = chosen
                && let Some(line_str) = doc.buffer.line_to_string(row.line_idx)
            {
                let clean = line_str.strip_suffix('\r').unwrap_or(&line_str);
                let s0 = row.seg_start.min(clean.len());
                let s1 = row.seg_end.min(clean.len()).max(s0);
                if clean.is_char_boundary(s0) && clean.is_char_boundary(s1) {
                    let seg = &clean[s0..s1];
                    let rel_byte = visual_col_to_byte(seg, target_col, tab_w);
                    return (row.abs_start + rel_byte).min(doc.buffer.len_bytes());
                }
            }
        }

        let line_count = doc.buffer.line_count().max(1);
        let rel_y = (pos.y - text_area.y + doc.scroll_y).max(0.0);
        let target_vrow = (rel_y / line_h) as usize;
        let (line_idx, subrow) = if self.config.soft_wrap {
            visual_row_to_logical(&doc.buffer, target_vrow, wrap_cols, tab_w)
        } else {
            (target_vrow.min(line_count.saturating_sub(1)), 0)
        };
        if let Some(line_str) = doc.buffer.line_to_string(line_idx)
            && let Some(range) = doc.buffer.line_range(line_idx)
        {
            let clean = line_str.strip_suffix('\r').unwrap_or(&line_str);
            if self.config.soft_wrap {
                let segs = wrap_line_ranges(clean, wrap_cols, tab_w);
                if let Some(&(s0, s1)) = segs.get(subrow.min(segs.len().saturating_sub(1)))
                    && clean.is_char_boundary(s0)
                    && clean.is_char_boundary(s1)
                {
                    let rel_byte = visual_col_to_byte(&clean[s0..s1], target_col, tab_w);
                    return (range.start + s0 + rel_byte).min(doc.buffer.len_bytes());
                }
            }
            let rel_byte = visual_col_to_byte(clean, target_col, tab_w);
            return (range.start + rel_byte).min(doc.buffer.len_bytes());
        }
        doc.buffer.line_to_byte(line_idx, target_col)
    }

    fn handle_editor_keyboard(&mut self, ui: &mut Ui<'_>) {
        let keys = ui.input().keys.clone();
        let typed = ui.input().text.clone();
        let mut cursor_moved = false;
        let mut had_ctrl_or_alt_key = false;

        for kev in keys {
            if !matches!(kev.action, KeyAction::Pressed | KeyAction::Repeated) {
                continue;
            }
            let mods = kev.modifiers;
            if mods.ctrl || mods.alt {
                had_ctrl_or_alt_key = true;
            }
            if mods.ctrl && !mods.alt {
                match kev.code {
                    KEY_A => {
                        self.active_doc_mut().buffer.select_all();
                    }
                    KEY_C => {
                        let copied = self.active_doc().buffer.copy_selected();
                        if !copied.is_empty() {
                            self.local_clipboard = copied.clone();
                            ui.set_clipboard(copied);
                        }
                    }
                    KEY_X => {
                        if self.active_doc().read_only {
                            self.set_error(String::from("Document is read-only."));
                        } else {
                            let before_line = self.active_doc().buffer.cursor_pos().line;
                            let sel_start_line = self
                                .active_doc()
                                .buffer
                                .byte_to_cursor_pos(self.active_doc().buffer.selection().start())
                                .line;
                            let cut = self.active_doc_mut().buffer.cut_selected();
                            if !cut.is_empty() {
                                let after_line = self.active_doc().buffer.cursor_pos().line;
                                self.local_clipboard = cut.clone();
                                ui.set_clipboard(cut);
                                self.active_doc_mut()
                                    .mark_edited(sel_start_line.min(before_line).min(after_line));
                                self.invalidate_search_cache();
                                cursor_moved = true;
                            }
                        }
                    }
                    KEY_V => {
                        if self.active_doc().read_only {
                            self.set_error(String::from("Document is read-only."));
                        } else {
                            let target_id = self.active_doc().id;
                            self.pending_clipboard_paste = Some((target_id, self.last_elapsed));
                            ui.request_clipboard();
                        }
                    }
                    KEY_Z => {
                        if self.active_doc().read_only {
                            self.set_error(String::from("Document is read-only."));
                        } else if mods.shift {
                            if self.active_doc_mut().buffer.redo() {
                                self.active_doc_mut().mark_edited(0);
                                self.invalidate_search_cache();
                                cursor_moved = true;
                            }
                        } else if self.active_doc_mut().buffer.undo() {
                            self.active_doc_mut().mark_edited(0);
                            self.invalidate_search_cache();
                            cursor_moved = true;
                        }
                    }
                    KEY_Y => {
                        if !self.active_doc().read_only && self.active_doc_mut().buffer.redo() {
                            self.active_doc_mut().mark_edited(0);
                            self.invalidate_search_cache();
                            cursor_moved = true;
                        }
                    }
                    KEY_LEFT => {
                        self.active_doc_mut().buffer.move_word_left(mods.shift);
                        cursor_moved = true;
                    }
                    KEY_RIGHT => {
                        self.active_doc_mut().buffer.move_word_right(mods.shift);
                        cursor_moved = true;
                    }
                    KEY_HOME => {
                        self.active_doc_mut().buffer.set_cursor(0, mods.shift);
                        cursor_moved = true;
                    }
                    KEY_END => {
                        let end = self.active_doc().buffer.len_bytes();
                        self.active_doc_mut().buffer.set_cursor(end, mods.shift);
                        cursor_moved = true;
                    }
                    KEY_BACKSPACE => {
                        if self.active_doc().read_only {
                            self.set_error(String::from("Document is read-only."));
                        } else {
                            let before_line = self.active_doc().buffer.cursor_pos().line;
                            let sel_start_line = self
                                .active_doc()
                                .buffer
                                .byte_to_cursor_pos(self.active_doc().buffer.selection().start())
                                .line;
                            if self.active_doc_mut().buffer.delete_word_backward() {
                                let after_line = self.active_doc().buffer.cursor_pos().line;
                                self.active_doc_mut().mark_edited(
                                    sel_start_line
                                        .min(before_line)
                                        .min(after_line)
                                        .saturating_sub(1),
                                );
                                self.invalidate_search_cache();
                                cursor_moved = true;
                            }
                        }
                    }
                    KEY_DELETE => {
                        if self.active_doc().read_only {
                            self.set_error(String::from("Document is read-only."));
                        } else {
                            let before_line = self.active_doc().buffer.cursor_pos().line;
                            let sel_start_line = self
                                .active_doc()
                                .buffer
                                .byte_to_cursor_pos(self.active_doc().buffer.selection().start())
                                .line;
                            if self.active_doc_mut().buffer.delete_word_forward() {
                                let after_line = self.active_doc().buffer.cursor_pos().line;
                                self.active_doc_mut()
                                    .mark_edited(sel_start_line.min(before_line).min(after_line));
                                self.invalidate_search_cache();
                                cursor_moved = true;
                            }
                        }
                    }
                    _ => {}
                }
            } else if !mods.ctrl && !mods.alt {
                match kev.code {
                    KEY_LEFT => {
                        self.active_doc_mut().buffer.move_left(mods.shift);
                        cursor_moved = true;
                    }
                    KEY_RIGHT => {
                        self.active_doc_mut().buffer.move_right(mods.shift);
                        cursor_moved = true;
                    }
                    KEY_UP => {
                        self.active_doc_mut().buffer.move_up(mods.shift);
                        cursor_moved = true;
                    }
                    KEY_DOWN => {
                        self.active_doc_mut().buffer.move_down(mods.shift);
                        cursor_moved = true;
                    }
                    KEY_HOME => {
                        self.active_doc_mut().buffer.move_line_start(mods.shift);
                        cursor_moved = true;
                    }
                    KEY_END => {
                        self.active_doc_mut().buffer.move_line_end(mods.shift);
                        cursor_moved = true;
                    }
                    KEY_PAGEUP => {
                        let rows = ((self.last_canvas_rect.h / self.last_line_h.max(16.0))
                            as usize)
                            .saturating_sub(2)
                            .max(1);
                        let pos = self.active_doc().buffer.cursor_pos();
                        let target = pos.line.saturating_sub(rows);
                        let b = self.active_doc().buffer.line_to_byte(target, pos.column);
                        self.active_doc_mut().buffer.set_cursor(b, mods.shift);
                        cursor_moved = true;
                    }
                    KEY_PAGEDOWN => {
                        let rows = ((self.last_canvas_rect.h / self.last_line_h.max(16.0))
                            as usize)
                            .saturating_sub(2)
                            .max(1);
                        let pos = self.active_doc().buffer.cursor_pos();
                        let max_l = self.active_doc().buffer.line_count().saturating_sub(1);
                        let target = (pos.line + rows).min(max_l);
                        let b = self.active_doc().buffer.line_to_byte(target, pos.column);
                        self.active_doc_mut().buffer.set_cursor(b, mods.shift);
                        cursor_moved = true;
                    }
                    KEY_ENTER => {
                        if self.active_doc().read_only {
                            self.set_error(String::from("Document is read-only."));
                        } else {
                            let auto = self.config.auto_indent;
                            let tw = self.config.tab_width;
                            let sp = self.config.use_spaces;
                            if self
                                .active_doc_mut()
                                .insert_newline_auto_indent(auto, tw, sp)
                            {
                                self.invalidate_search_cache();
                                cursor_moved = true;
                            }
                        }
                    }
                    KEY_TAB => {
                        if self.active_doc().read_only {
                            self.set_error(String::from("Document is read-only."));
                        } else {
                            let tw = self.config.tab_width;
                            let sp = self.config.use_spaces;
                            let ok = if mods.shift {
                                self.active_doc_mut().unindent_selection(tw)
                            } else {
                                self.active_doc_mut().indent_or_insert_tab(tw, sp)
                            };
                            if ok {
                                self.invalidate_search_cache();
                                cursor_moved = true;
                            }
                        }
                    }
                    KEY_BACKSPACE => {
                        if self.active_doc().read_only {
                            self.set_error(String::from("Document is read-only."));
                        } else {
                            let before_line = self.active_doc().buffer.cursor_pos().line;
                            let sel_start_line = self
                                .active_doc()
                                .buffer
                                .byte_to_cursor_pos(self.active_doc().buffer.selection().start())
                                .line;
                            if self.active_doc_mut().buffer.delete_backward() {
                                let after_line = self.active_doc().buffer.cursor_pos().line;
                                self.active_doc_mut().mark_edited(
                                    sel_start_line
                                        .min(before_line)
                                        .min(after_line)
                                        .saturating_sub(1),
                                );
                                self.invalidate_search_cache();
                                cursor_moved = true;
                            }
                        }
                    }
                    KEY_DELETE => {
                        if self.active_doc().read_only {
                            self.set_error(String::from("Document is read-only."));
                        } else {
                            let before_line = self.active_doc().buffer.cursor_pos().line;
                            let sel_start_line = self
                                .active_doc()
                                .buffer
                                .byte_to_cursor_pos(self.active_doc().buffer.selection().start())
                                .line;
                            if self.active_doc_mut().buffer.delete_forward() {
                                let after_line = self.active_doc().buffer.cursor_pos().line;
                                self.active_doc_mut()
                                    .mark_edited(sel_start_line.min(before_line).min(after_line));
                                self.invalidate_search_cache();
                                cursor_moved = true;
                            }
                        }
                    }
                    _ => {}
                }
            }
        }

        if !typed.is_empty() && !had_ctrl_or_alt_key {
            let filtered: String = typed
                .chars()
                .filter(|&c| !c.is_control() || c == '\t')
                .collect();
            if !filtered.is_empty() {
                if self.active_doc().read_only {
                    self.set_error(String::from("Document is read-only."));
                } else {
                    let before_line = self.active_doc().buffer.cursor_pos().line;
                    let sel_start_line = self
                        .active_doc()
                        .buffer
                        .byte_to_cursor_pos(self.active_doc().buffer.selection().start())
                        .line;
                    if self.active_doc_mut().buffer.insert(&filtered) {
                        let after_line = self.active_doc().buffer.cursor_pos().line;
                        self.active_doc_mut()
                            .mark_edited(sel_start_line.min(before_line).min(after_line));
                        self.invalidate_search_cache();
                        cursor_moved = true;
                    }
                }
            }
        }

        if cursor_moved {
            self.schedule_word_count_if_needed(self.active_tab);
            self.ensure_cursor_visible();
        }
    }

    fn draw_status_bar(&mut self, ui: &mut Ui<'_>, rect: RectF) {
        let colors = *ui.colors();
        let fonts = *ui.fonts();
        ui.painter().fill_rect(rect, colors.surface2);
        ui.painter().hline(rect.x, rect.y, rect.w, colors.line);

        let doc = self.active_doc();
        let pos = doc.buffer.cursor_pos();
        let sel = doc.buffer.selection();
        let pos_text = if sel.is_empty() {
            format!("Ln {}, Col {}", pos.line + 1, pos.column + 1)
        } else {
            format!(
                "Ln {}, Col {} ({} B sel)",
                pos.line + 1,
                pos.column + 1,
                sel.end() - sel.start()
            )
        };
        let words_text = if doc.word_count_stale {
            String::from("... words")
        } else {
            format!(
                "{} {}",
                doc.word_count,
                if doc.word_count == 1 { "word" } else { "words" }
            )
        };

        let mut st = fonts.caption;
        st.color = colors.text2.premultiplied();
        let ty = rect.y + 6.0;
        let mut lx = rect.x + 10.0;
        ui.painter().text(Point::new(lx, ty), &pos_text, st);
        lx += ui.measure_text(&pos_text, st).w + 18.0;
        ui.painter().text(Point::new(lx, ty), &words_text, st);
        lx += ui.measure_text(&words_text, st).w + 18.0;

        if doc.read_only {
            let mut ro_st = fonts.caption;
            ro_st.color = colors.warn_text.premultiplied();
            ui.painter().text(Point::new(lx, ty), "Read-Only", ro_st);
            lx += 70.0;
        }
        if doc.saving {
            ui.painter().text(Point::new(lx, ty), "Saving...", st);
        }

        // Right-aligned interactive indicators: Zoom %, Language, Line Ending, Encoding.
        let zoom_pct = (self.config.font_size * 100) / DEFAULT_FONT_SIZE;
        let zoom_str = format!("{zoom_pct}%");
        let lang_str = doc.language.name();
        let eol_str = doc.line_ending.name();
        let enc_str = doc.encoding.name();

        let mut rx = rect.right() - 10.0;

        let zw = ui.measure_text(&zoom_str, st).w + 10.0;
        rx -= zw;
        let zr = RectF::new(rx, rect.y + 2.0, zw, rect.h - 4.0);
        let zid = ui.make_id("te_st_zoom");
        let zresp = ui.interact(zid, zr, true);
        ui.record_widget(zid, "status_item", "Zoom", zr);
        if zresp.hovered {
            ui.set_pointer(PointerShape::Hand);
            ui.painter().fill_round_rect(zr, 3.0, colors.hover);
        }
        ui.painter().text(Point::new(zr.x + 5.0, ty), zoom_str, st);
        if zresp.clicked {
            self.reset_zoom();
        }
        rx -= 8.0;

        let lw = ui.measure_text(lang_str, st).w + 12.0;
        rx -= lw;
        let lr = RectF::new(rx, rect.y + 2.0, lw, rect.h - 4.0);
        let lid = ui.make_id("te_st_lang");
        let lresp = ui.interact(lid, lr, true);
        ui.record_widget(lid, "status_item", format!("Language: {lang_str}"), lr);
        if lresp.hovered {
            ui.set_pointer(PointerShape::Hand);
            ui.painter().fill_round_rect(lr, 3.0, colors.hover);
        }
        ui.painter().text(Point::new(lr.x + 6.0, ty), lang_str, st);
        if lresp.clicked {
            self.popup = if self.popup == ActivePopup::LanguagePicker {
                ActivePopup::None
            } else {
                ActivePopup::LanguagePicker
            };
        }
        rx -= 8.0;

        let ew = ui.measure_text(eol_str, st).w + 12.0;
        rx -= ew;
        let er = RectF::new(rx, rect.y + 2.0, ew, rect.h - 4.0);
        let eid = ui.make_id("te_st_eol");
        let eresp = ui.interact(eid, er, true);
        ui.record_widget(eid, "status_item", format!("Line Ending: {eol_str}"), er);
        if eresp.hovered {
            ui.set_pointer(PointerShape::Hand);
            ui.painter().fill_round_rect(er, 3.0, colors.hover);
        }
        ui.painter().text(Point::new(er.x + 6.0, ty), eol_str, st);
        if eresp.clicked && !self.active_doc().read_only {
            let next = self.active_doc().line_ending.toggle();
            self.active_doc_mut().line_ending = next;
            self.active_doc_mut().dirty = true;
        }
        rx -= 8.0;

        let enc_w = ui.measure_text(enc_str, st).w + 10.0;
        rx -= enc_w;
        ui.painter().text(Point::new(rx + 5.0, ty), enc_str, st);
    }

    fn draw_popups(&mut self, ui: &mut Ui<'_>, win: Size) {
        let colors = *ui.colors();
        let metrics = *ui.metrics();
        let fonts = *ui.fonts();

        match self.popup {
            ActivePopup::None => {}
            ActivePopup::RecentFiles => {
                let items = self.config.recent_files.clone();
                let row_h = 28.0;
                let h = (items.len().max(1) as f32 * row_h + 12.0).min(win.h - 80.0);
                let w = 300.0_f32.min(win.w - 20.0);
                let pop_r = RectF::new((win.w - w - 8.0).max(8.0), TOOLBAR_H + 2.0, w, h);
                ui.painter()
                    .fill_round_rect(pop_r, metrics.radius_control, colors.surface);
                ui.painter().stroke_round_rect(
                    pop_r,
                    metrics.radius_control,
                    1.0,
                    colors.line_strong,
                );
                if items.is_empty() {
                    let mut st = fonts.caption;
                    st.color = colors.text3.premultiplied();
                    ui.painter().text(
                        Point::new(pop_r.x + 12.0, pop_r.y + 10.0),
                        "No recent files yet.",
                        st,
                    );
                } else {
                    let mut open_req: Option<String> = None;
                    for (i, path) in items.iter().enumerate() {
                        let rr = RectF::new(
                            pop_r.x + 4.0,
                            pop_r.y + 6.0 + i as f32 * row_h,
                            pop_r.w - 8.0,
                            row_h - 2.0,
                        );
                        let rid = ui.make_id(("te_recent_item", i));
                        let resp = ui.interact(rid, rr, true);
                        ui.record_widget(rid, "menu_item", path.clone(), rr);
                        if resp.hovered {
                            ui.set_pointer(PointerShape::Hand);
                            ui.painter()
                                .fill_round_rect(rr, metrics.radius_small, colors.hover);
                        }
                        let mut st = fonts.body;
                        st.color = colors.text.premultiplied();
                        let shown = truncate_to_width(ui, path, st, rr.w - 16.0);
                        ui.painter()
                            .text(Point::new(rr.x + 8.0, rr.y + 5.0), shown, st);
                        if resp.clicked {
                            open_req = Some(path.clone());
                        }
                    }
                    if let Some(p) = open_req {
                        self.popup = ActivePopup::None;
                        self.open_path(&p, false);
                    }
                }
            }
            ActivePopup::LanguagePicker => {
                let row_h = 26.0;
                let h = ALL_LANGUAGES.len() as f32 * row_h + 12.0;
                let w = 156.0;
                let pop_r = RectF::new(
                    (win.w - w - 56.0).max(8.0),
                    (win.h - STATUSBAR_H - h - 4.0).max(TOOLBAR_H),
                    w,
                    h,
                );
                ui.painter()
                    .fill_round_rect(pop_r, metrics.radius_control, colors.surface);
                ui.painter().stroke_round_rect(
                    pop_r,
                    metrics.radius_control,
                    1.0,
                    colors.line_strong,
                );
                let active_lang = self.active_doc().language;
                let mut picked: Option<Language> = None;
                for (i, &lang) in ALL_LANGUAGES.iter().enumerate() {
                    let rr = RectF::new(
                        pop_r.x + 4.0,
                        pop_r.y + 6.0 + i as f32 * row_h,
                        pop_r.w - 8.0,
                        row_h - 2.0,
                    );
                    let lid = ui.make_id(("te_lang_item", i));
                    let resp = ui.interact(lid, rr, true);
                    ui.record_widget(lid, "menu_item", lang.name(), rr);
                    if lang == active_lang {
                        ui.painter()
                            .fill_round_rect(rr, metrics.radius_small, colors.accent_soft);
                    } else if resp.hovered {
                        ui.painter()
                            .fill_round_rect(rr, metrics.radius_small, colors.hover);
                    }
                    if resp.hovered {
                        ui.set_pointer(PointerShape::Hand);
                    }
                    let mut st = if lang == active_lang {
                        fonts.strong
                    } else {
                        fonts.body
                    };
                    st.color = if lang == active_lang {
                        colors.accent_text.premultiplied()
                    } else {
                        colors.text.premultiplied()
                    };
                    ui.painter()
                        .text(Point::new(rr.x + 10.0, rr.y + 4.0), lang.name(), st);
                    if resp.clicked {
                        picked = Some(lang);
                    }
                }
                if let Some(lang) = picked {
                    self.active_doc_mut().set_language(lang);
                    self.popup = ActivePopup::None;
                }
            }
        }
    }

    fn draw_dialogs(&mut self, ui: &mut Ui<'_>) {
        let current = self.dialog.clone();
        match current {
            ActiveDialog::None => {}
            ActiveDialog::OpenFile { mut path_input } => {
                match ui.file_chooser(FileChooserMode::OpenFile, &mut path_input) {
                    FileChooserResult::Pending => {
                        self.dialog = ActiveDialog::OpenFile { path_input };
                    }
                    FileChooserResult::Selected(chosen) => {
                        self.dialog = ActiveDialog::None;
                        self.open_path(&chosen, false);
                    }
                    FileChooserResult::Cancelled => {
                        self.dialog = ActiveDialog::None;
                    }
                }
            }
            ActiveDialog::SaveFile {
                doc_id,
                mut path_input,
                close_after,
                quit_after,
            } => match ui.file_chooser(FileChooserMode::SaveFile, &mut path_input) {
                FileChooserResult::Pending => {
                    self.dialog = ActiveDialog::SaveFile {
                        doc_id,
                        path_input,
                        close_after,
                        quit_after,
                    };
                }
                FileChooserResult::Selected(chosen) => {
                    self.dialog = ActiveDialog::None;
                    self.save_doc_to_path(doc_id, chosen, close_after, quit_after);
                }
                FileChooserResult::Cancelled => {
                    self.dialog = ActiveDialog::None;
                }
            },
            ActiveDialog::UnsavedTab { doc_id } => {
                let title = self
                    .docs
                    .iter()
                    .find(|d| d.id == doc_id)
                    .map(|d| d.title.clone())
                    .unwrap_or_else(|| String::from("document"));
                let mut choice: Option<&str> = None;
                let spec = DialogSpec {
                    id: ui.make_id("te_unsaved_tab_dlg"),
                    title: String::from("Unsaved Changes"),
                    size: Size::new(400.0, 172.0),
                    modal: true,
                    native_window: false,
                };
                ui.dialog(spec, |ui| {
                    ui.label(&format!(
                        "Save changes to '{title}' before closing this tab?"
                    ));
                    ui.row_with(StackLayout::row(8.0), |row| {
                        if row.primary_button("Save").clicked {
                            choice = Some("save");
                        }
                        if row.danger_button("Discard").clicked {
                            choice = Some("discard");
                        }
                        if row.button("Cancel").clicked {
                            choice = Some("cancel");
                        }
                    });
                });
                match choice {
                    Some("save") => {
                        self.dialog = ActiveDialog::None;
                        if let Some(idx) = self.docs.iter().position(|d| d.id == doc_id) {
                            self.save_tab(idx, true, false);
                        }
                    }
                    Some("discard") => {
                        self.dialog = ActiveDialog::None;
                        self.force_close_tab_by_id(doc_id);
                    }
                    Some("cancel") => {
                        self.dialog = ActiveDialog::None;
                    }
                    _ => {}
                }
            }
            ActiveDialog::UnsavedQuit => {
                let dirty_count = self.docs.iter().filter(|d| d.dirty).count();
                let mut choice: Option<&str> = None;
                let spec = DialogSpec {
                    id: ui.make_id("te_unsaved_quit_dlg"),
                    title: String::from("Unsaved Work"),
                    size: Size::new(420.0, 176.0),
                    modal: true,
                    native_window: false,
                };
                ui.dialog(spec, |ui| {
                    ui.label(&format!(
                        "You have {dirty_count} unsaved {}. Save before closing?",
                        if dirty_count == 1 {
                            "document"
                        } else {
                            "documents"
                        }
                    ));
                    ui.row_with(StackLayout::row(8.0), |row| {
                        if row.primary_button("Save All").clicked {
                            choice = Some("save_all");
                        }
                        if row.danger_button("Discard All").clicked {
                            choice = Some("discard_all");
                        }
                        if row.button("Cancel").clicked {
                            choice = Some("cancel");
                        }
                    });
                });
                match choice {
                    Some("save_all") => {
                        self.dialog = ActiveDialog::None;
                        if let Some(idx) = self.docs.iter().position(|d| d.dirty) {
                            self.active_tab = idx;
                            self.save_tab(idx, false, true);
                        } else {
                            self.allow_close_now = true;
                            self.request_close_after_save = true;
                        }
                    }
                    Some("discard_all") => {
                        self.dialog = ActiveDialog::None;
                        for d in &mut self.docs {
                            if let Some(rec) = d.recovery_path.take() {
                                remove_recovery_snapshot(&rec);
                            }
                            d.dirty = false;
                        }
                        self.allow_close_now = true;
                        self.request_close_after_save = true;
                    }
                    Some("cancel") => {
                        self.dialog = ActiveDialog::None;
                    }
                    _ => {}
                }
            }
        }
    }
}

impl App for TextEditApp {
    fn update(&mut self, ui: &mut Ui<'_>) {
        self.poll_background_workers();

        let elapsed = ui.input().elapsed;
        self.last_elapsed = elapsed;
        self.pump_debounced_word_counts(elapsed);
        if elapsed.saturating_sub(self.last_disk_poll) >= Duration::from_millis(1500) {
            self.last_disk_poll = elapsed;
            self.poll_disk_changes_now();
        }
        if elapsed.saturating_sub(self.last_recovery_save) >= Duration::from_secs(15) {
            self.last_recovery_save = elapsed;
            self.flush_recovery_periodic();
        }

        self.handle_global_shortcuts(ui);

        let win = ui.window_size();
        self.last_window_size = win;
        let width = win.w;
        let height = win.h;

        self.draw_toolbar(ui, RectF::new(0.0, 0.0, width, TOOLBAR_H));
        self.draw_tab_bar(ui, RectF::new(0.0, TOOLBAR_H, width, TABBAR_H));

        let mut y = TOOLBAR_H + TABBAR_H;
        y = self.draw_banners(ui, y, width);
        y = self.draw_find_replace_bar(ui, y, width);
        y = self.draw_goto_bar(ui, y, width);

        let canvas_h = (height - y - STATUSBAR_H).max(60.0);
        self.draw_editor_canvas(ui, RectF::new(0.0, y, width, canvas_h));
        self.draw_status_bar(
            ui,
            RectF::new(0.0, height - STATUSBAR_H, width, STATUSBAR_H),
        );
        self.draw_popups(ui, win);
        self.draw_dialogs(ui);

        if self.request_close_after_save {
            self.request_close_after_save = false;
            ui.close_window();
        }
    }

    fn on_event(&mut self, event: &UiEvent) {
        if let UiEvent::Configure { width, height, .. } = event
            && *width >= 200.0
            && *height >= 200.0
        {
            let w = round_nonneg_f32(*width);
            let h = round_nonneg_f32(*height);
            if (self.config.window_width - w).abs() >= 1.0
                || (self.config.window_height - h).abs() >= 1.0
            {
                self.config.window_width = w;
                self.config.window_height = h;
                self.persist_config();
            }
        }
    }

    fn on_close_requested(&mut self) -> bool {
        if self.allow_close_now {
            self.persist_config();
            return true;
        }
        if self.docs.iter().any(|d| d.dirty) {
            self.dialog = ActiveDialog::UnsavedQuit;
            false
        } else {
            for d in &mut self.docs {
                if let Some(rec) = d.recovery_path.take() {
                    remove_recovery_snapshot(&rec);
                }
            }
            self.persist_config();
            true
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_highlighted_segment(
    ui: &mut Ui<'_>,
    seg: &str,
    seg_offset: usize,
    tokens: &[Token],
    origin_x: f32,
    y: f32,
    char_w: f32,
    tab_w: usize,
    show_ws: bool,
    base_style: TextStyle,
    syntax: &fe_theme::SyntaxColors,
    colors: &fe_theme::Colors,
    clip: RectF,
) {
    let seg_end = seg_offset + seg.len();
    let mut pos = 0usize;
    let mut col = 0usize;

    // Emit spans aligned to token boundaries, filling gaps as Normal text.
    let mut tok_idx = tokens.partition_point(|t| t.end <= seg_offset);
    while pos < seg.len() {
        let abs_pos = seg_offset + pos;
        let (span_end, kind) = if let Some(tok) = tokens.get(tok_idx) {
            if tok.start >= seg_end {
                (seg.len(), crate::syntax::TokenKind::Normal)
            } else if abs_pos < tok.start {
                (
                    (tok.start - seg_offset).min(seg.len()),
                    crate::syntax::TokenKind::Normal,
                )
            } else {
                let end = (tok.end.min(seg_end) - seg_offset).min(seg.len());
                tok_idx += 1;
                (end, tok.kind)
            }
        } else {
            (seg.len(), crate::syntax::TokenKind::Normal)
        };

        if span_end <= pos {
            break;
        }
        let slice = &seg[pos..span_end];
        let mut st = base_style;
        st.color = token_color(kind, syntax, colors).premultiplied();

        let start_col = col;
        let x = origin_x + start_col as f32 * char_w;
        let expanded = expand_segment_text(slice, start_col, tab_w, show_ws);
        let span_cols = expanded.chars().count();
        let span_w = span_cols as f32 * char_w;
        if x + span_w >= clip.x && x <= clip.right() {
            if show_ws && slice.bytes().any(|b| b == b' ' || b == b'\t') {
                // Draw non-whitespace in token color and whitespace markers in muted text3.
                draw_with_ws_markers(
                    ui,
                    slice,
                    start_col,
                    origin_x,
                    y,
                    char_w,
                    tab_w,
                    st,
                    colors.text3,
                );
            } else {
                ui.painter().text(Point::new(x, y), expanded, st);
            }
        }
        col += span_cols;
        pos = span_end;
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_with_ws_markers(
    ui: &mut Ui<'_>,
    slice: &str,
    mut col: usize,
    origin_x: f32,
    y: f32,
    char_w: f32,
    tab_w: usize,
    text_st: TextStyle,
    ws_color: Color,
) {
    let mut ws_st = text_st;
    ws_st.color = ws_color.premultiplied();
    let mut run = String::new();
    let mut run_col = col;
    for ch in slice.chars() {
        if ch == ' ' {
            if !run.is_empty() {
                ui.painter().text(
                    Point::new(origin_x + run_col as f32 * char_w, y),
                    &run,
                    text_st,
                );
                run.clear();
            }
            ui.painter()
                .text(Point::new(origin_x + col as f32 * char_w, y), "·", ws_st);
            col += 1;
            run_col = col;
        } else if ch == '\t' {
            if !run.is_empty() {
                ui.painter().text(
                    Point::new(origin_x + run_col as f32 * char_w, y),
                    &run,
                    text_st,
                );
                run.clear();
            }
            let tw = tab_w.max(1);
            let adv = tw - (col % tw);
            ui.painter()
                .text(Point::new(origin_x + col as f32 * char_w, y), "→", ws_st);
            col += adv;
            run_col = col;
        } else {
            run.push(ch);
            col += 1;
        }
    }
    if !run.is_empty() {
        ui.painter().text(
            Point::new(origin_x + run_col as f32 * char_w, y),
            run,
            text_st,
        );
    }
}

fn expand_segment_text(slice: &str, start_col: usize, tab_w: usize, show_ws: bool) -> String {
    if !slice.contains('\t') && !show_ws {
        return String::from(slice);
    }
    let mut out = String::with_capacity(slice.len());
    let mut col = start_col;
    for ch in slice.chars() {
        if ch == '\t' {
            let tw = tab_w.max(1);
            let adv = tw - (col % tw);
            for _ in 0..adv {
                out.push(' ');
            }
            col += adv;
        } else {
            out.push(ch);
            col += 1;
        }
    }
    out
}

fn visual_col_of_byte(seg: &str, byte_idx: usize, tab_w: usize) -> usize {
    let tw = tab_w.max(1);
    let clamped = byte_idx.min(seg.len());
    let mut col = 0usize;
    for (idx, ch) in seg.char_indices() {
        if idx >= clamped {
            break;
        }
        col += if ch == '\t' { tw - (col % tw) } else { 1 };
    }
    col
}

fn visual_col_to_byte(seg: &str, target_col: usize, tab_w: usize) -> usize {
    let tw = tab_w.max(1);
    let mut col = 0usize;
    for (idx, ch) in seg.char_indices() {
        if col >= target_col {
            return idx;
        }
        let adv = if ch == '\t' { tw - (col % tw) } else { 1 };
        if target_col < col + adv {
            return if target_col - col < adv / 2 {
                idx
            } else {
                idx + ch.len_utf8()
            };
        }
        col += adv;
    }
    seg.len()
}

fn line_visual_row_count(
    buffer: &EditBuffer,
    line_idx: usize,
    wrap_cols: usize,
    tab_w: usize,
) -> usize {
    let Some(range) = buffer.line_range(line_idx) else {
        return 1;
    };
    let byte_len = range.end.saturating_sub(range.start);
    if byte_len == 0 {
        return 1;
    }
    if byte_len.saturating_mul(tab_w.max(1)) <= wrap_cols.max(8) {
        return 1;
    }
    let Some(line_str) = buffer.line_to_string(line_idx) else {
        return 1;
    };
    let clean = line_str.strip_suffix('\r').unwrap_or(&line_str);
    wrap_line_ranges(clean, wrap_cols, tab_w).len().max(1)
}

fn total_visual_rows(buffer: &EditBuffer, wrap_cols: usize, tab_w: usize) -> usize {
    let n = buffer.line_count().max(1);
    let mut total = 0usize;
    for i in 0..n {
        total += line_visual_row_count(buffer, i, wrap_cols, tab_w);
    }
    total.max(1)
}

fn visual_row_to_logical(
    buffer: &EditBuffer,
    target_vrow: usize,
    wrap_cols: usize,
    tab_w: usize,
) -> (usize, usize) {
    let n = buffer.line_count().max(1);
    let mut acc = 0usize;
    for i in 0..n {
        let rows = line_visual_row_count(buffer, i, wrap_cols, tab_w);
        if target_vrow < acc + rows {
            return (i, target_vrow - acc);
        }
        acc += rows;
    }
    (n.saturating_sub(1), 0)
}

fn cursor_visual_row(
    buffer: &EditBuffer,
    cursor_line: usize,
    cursor_byte: usize,
    wrap_cols: usize,
    tab_w: usize,
) -> usize {
    let mut vrow = 0usize;
    for i in 0..cursor_line {
        vrow += line_visual_row_count(buffer, i, wrap_cols, tab_w);
    }
    if let Some(range) = buffer.line_range(cursor_line)
        && let Some(line_str) = buffer.line_to_string(cursor_line)
    {
        let clean = line_str.strip_suffix('\r').unwrap_or(&line_str);
        let rel = cursor_byte.saturating_sub(range.start).min(clean.len());
        let rows = wrap_line_ranges(clean, wrap_cols, tab_w);
        for (idx, &(s, e)) in rows.iter().enumerate() {
            if rel < e || (rel == e && idx + 1 == rows.len()) {
                return vrow + idx;
            }
            if rel < s {
                return vrow + idx;
            }
        }
        return vrow + rows.len().saturating_sub(1);
    }
    vrow
}

fn parse_line_col(input: &str) -> Option<(usize, usize)> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some((l, c)) = trimmed.split_once(':') {
        let ln = l.trim().parse::<usize>().ok()?;
        let col = c.trim().parse::<usize>().ok()?;
        if ln == 0 || col == 0 {
            return None;
        }
        Some((ln, col))
    } else {
        let ln = trimmed.parse::<usize>().ok()?;
        if ln == 0 {
            return None;
        }
        Some((ln, 1))
    }
}

fn truncate_to_width(ui: &Ui<'_>, text: &str, style: TextStyle, max_w: f32) -> String {
    if ui.measure_text(text, style).w <= max_w {
        return String::from(text);
    }
    let mut out = String::new();
    for ch in text.chars() {
        out.push(ch);
        let cand = format!("{out}...");
        if ui.measure_text(&cand, style).w > max_w {
            out.pop();
            break;
        }
    }
    out.push_str("...");
    out
}

fn count_digits(mut n: usize) -> usize {
    let mut d = 1usize;
    while n >= 10 {
        n /= 10;
        d += 1;
    }
    d
}

fn round_nonneg_f32(v: f32) -> f32 {
    if v <= 0.0 {
        0.0
    } else {
        (v + 0.5) as u32 as f32
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fe_ui::testing::{TestApp, TestConfig};

    #[test]
    fn async_load_error_closes_placeholder_tab_and_clears_loading() {
        let mut app = TextEditApp::new(TextEditOptions {
            config: EditorConfig::default(),
            config_path: None,
            recovery_dir: None,
            launch: LaunchArgs::default(),
            proxy: None,
        });
        app.set_active_text("keep me\n", None);
        let kept_id = app.active_doc().id;

        // Allocate a second tab in loading state and submit a failing IoTask::Load.
        let placeholder_id =
            app.alloc_tab_for_open("/nonexistent/ferrite_missing_async.txt", false);
        assert_eq!(app.tab_count(), 2);
        app.active_doc_mut().loading = true;
        // Saving while loading must be blocked with a clear error banner.
        app.save_active_as();
        assert_eq!(app.dialog, ActiveDialog::None);
        assert!(app.notice.as_ref().is_some_and(|n| n.is_error));

        app.io_worker.submit(IoTask::Load {
            doc_id: placeholder_id,
            path: String::from("/nonexistent/ferrite_missing_async.txt"),
            read_only: false,
        });

        let mut ta = TestApp::new(app, TestConfig::new(800.0, 500.0)).expect("TestApp");
        for _ in 0..200 {
            ta.step();
            if ta.app().tab_count() == 1 && !ta.app().active_doc().loading {
                break;
            }
            fe_ulib::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(ta.app().tab_count(), 1);
        assert_eq!(ta.app().active_doc().id, kept_id);
        assert!(!ta.app().active_doc().loading);
        assert!(ta.app().notice.as_ref().is_some_and(|n| n.is_error));
    }

    #[test]
    fn point_to_byte_handles_stale_cache_and_soft_wrap_fallback() {
        let cfg = EditorConfig {
            soft_wrap: true,
            ..EditorConfig::default()
        };
        let mut app = TextEditApp::new(TextEditOptions {
            config: cfg,
            config_path: None,
            recovery_dir: None,
            launch: LaunchArgs::default(),
            proxy: None,
        });
        app.set_active_text("0123456789abcdefghij0123456789\nsecond\n", None);
        // Simulate stale rendered_rows from a different document/revision.
        app.rendered_rows.push(RenderedVisualRow {
            line_idx: 0,
            seg_start: 0,
            seg_end: 5,
            abs_start: 0,
            y: 0.0,
        });
        app.rendered_rows_key = Some(RenderedRowsKey {
            doc_id: 9999,
            edit_revision: 9999,
            soft_wrap: true,
            wrap_cols: 10,
            tab_w: 4,
            scroll_y_bits: 0,
        });
        let area = RectF::new(0.0, 0.0, 120.0, 200.0);
        // Second visual row (y = 25.0 with line_h = 20.0) in 10-col wrap must land in bytes 10..20 of line 0.
        let off = app.point_to_byte(Point::new(16.0, 25.0), area, 8.0, 20.0, 10);
        assert!(
            (10..=20).contains(&off),
            "soft-wrap fallback landed at unexpected offset {off}"
        );
    }
}
