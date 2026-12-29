//! Multi-tab terminal editor state machine, commands, overlays and rendering.

use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use fe_ulib::Errno;
use fe_ulib::path;
use fe_util::text::fuzzy::fuzzy_match;
use fe_util::text::width::char_width;

use crate::buffer::{EditKind, LineEnding, TextBuffer};
use crate::input::{InputEvent, KeyCode, KeyEvent, MouseAction, MouseEvent};
use crate::screen::{CellStyle, Grid, ScreenRenderer};
use crate::search::{CompiledQuery, SearchMatch, SearchOptions};
use crate::storage::{self, DiskStamp};
use crate::syntax::{Language, LineState, TokenKind, tokenize_line};

/// Default visual tab stop width in columns.
const TAB_WIDTH: usize = 4;
/// Maximum bytes scanned in each direction for matching bracket highlight.
const BRACKET_SCAN_LIMIT: usize = 65_536;
/// Number of lines scrolled per mouse wheel notch.
const WHEEL_SCROLL_LINES: usize = 3;
/// Maximum lines scanned backwards when computing syntax state for deep jumps.
const SYNTAX_LOOKBACK_LINES: usize = 256;

/// External side effects requested by [`Editor`] from the host runtime loop.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EditorAction {
    /// Continue editing normally.
    None,
    /// Exit the editor cleanly with the given exit code.
    Quit(i32),
    /// Emit an OSC 52 sequence for the copied text.
    CopyOsc52(String),
    /// Temporarily restore cooked terminal mode and save the active tab via sudo.
    SudoSave {
        /// Index of the tab being saved.
        tab_index: usize,
        /// Target file path.
        target_path: String,
        /// Follow-up action once the sudo save succeeds.
        after: AfterSave,
    },
}

/// Interactive prompt or overlay mode.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Normal document editing.
    Normal,
    /// Live incremental search (`Ctrl-F`).
    Find {
        /// Current search input text.
        query: String,
        /// Cursor offset before find started.
        origin: usize,
        /// Active error when regex syntax is invalid.
        error: Option<String>,
    },
    /// Step 1 of Replace (`Ctrl-R`): enter find pattern.
    ReplaceFind {
        /// Pattern text.
        query: String,
        /// Active error when regex syntax is invalid.
        error: Option<String>,
    },
    /// Step 2 of Replace: enter replacement string with live preview.
    ReplaceWith {
        /// Pattern text.
        query: String,
        /// Replacement text or regex template.
        replacement: String,
        /// Current match being previewed.
        current: Option<SearchMatch>,
    },
    /// Step 3 of Replace: interactive confirm (`y`/`n`/`a`/`Esc`).
    ReplaceConfirm {
        /// Pattern text.
        query: String,
        /// Replacement text or regex template.
        replacement: String,
        /// Current match highlighted for action.
        current: Option<SearchMatch>,
        /// Count of replacements applied so far.
        replaced: usize,
    },
    /// Go to line (`Ctrl-G`).
    GoToLine {
        /// User input (`line` or `line:col`).
        input: String,
    },
    /// Save unnamed buffer as (`Ctrl-S`).
    SaveAs {
        /// Target path input.
        input: String,
        /// Close or quit after saving completes.
        after: AfterSave,
    },
    /// Open file in a new tab (`Ctrl-O`).
    OpenFile {
        /// Path input.
        input: String,
    },
    /// Unsaved changes confirmation on quit or tab close.
    ConfirmQuit {
        /// True when closing only the active tab rather than quitting all.
        close_tab_only: bool,
    },
    /// Target file modified externally on disk.
    ConfirmOverwrite {
        /// Target path.
        target_path: String,
        /// Action after save succeeds.
        after: AfterSave,
    },
    /// Permission denied when saving, asking whether to run sudo.
    ConfirmSudo {
        /// Target path.
        target_path: String,
        /// Action after save succeeds.
        after: AfterSave,
    },
    /// Crash recovery swap file detected on open.
    ConfirmRecovery {
        /// Path of the swap file.
        swap_path: String,
    },
    /// Full keybinding help overlay (`F1`).
    Help {
        /// Scroll offset into the help rows.
        scroll: usize,
    },
    /// Fuzzy command palette (`Ctrl-P`).
    Palette {
        /// Filter input.
        query: String,
        /// Highlighted index in filtered commands.
        selected: usize,
    },
}

/// Follow-up action after a save completes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AfterSave {
    /// Stay in the editor.
    Stay,
    /// Close the saved tab.
    CloseTab,
    /// Quit the editor if no other dirty tabs remain.
    Quit,
}

/// One open document tab.
#[derive(Debug)]
pub struct Tab {
    /// Underlying text buffer and undo/redo history.
    pub buffer: TextBuffer,
    /// File path on disk, if backed by a file.
    pub path: Option<String>,
    /// Short display title for the tab bar and status bar.
    pub title: String,
    /// Active syntax highlighting language.
    pub language: Language,
    /// Cursor byte offset in `buffer`.
    pub cursor: usize,
    /// Selection anchor byte offset, or `None` when nothing is selected.
    pub anchor: Option<usize>,
    /// Sticky visual column preserved during vertical movement.
    pub desired_col: Option<usize>,
    /// Top visible buffer line index.
    pub scroll_line: usize,
    /// Top sub-row offset inside `scroll_line` when soft wrap is active.
    pub scroll_subrow: usize,
    /// Horizontal scroll offset in visual columns when soft wrap is off.
    pub scroll_x: usize,
    /// Recorded disk fingerprint when opened or saved.
    pub stamp: Option<DiskStamp>,
    /// Prevent edits when true (e.g. binary files).
    pub read_only: bool,
    /// True when binary content was detected on open.
    pub is_binary: bool,
    /// Cached syntax state at the start of each line.
    line_states: Vec<LineState>,
    /// Lowest line index whose cached syntax state may be stale.
    syntax_dirty_from: usize,
    /// Revision last flushed to a crash recovery swap file.
    pub last_swap_rev: u64,
    /// Edits since the last swap write.
    pub edits_since_swap: usize,
    /// Swap file found when opening this tab, awaiting user decision.
    pub pending_recovery: Option<String>,
}

impl Tab {
    /// Create an empty unnamed tab.
    pub fn empty() -> Self {
        Self {
            buffer: TextBuffer::new(),
            path: None,
            title: String::from("untitled"),
            language: Language::Plain,
            cursor: 0,
            anchor: None,
            desired_col: None,
            scroll_line: 0,
            scroll_subrow: 0,
            scroll_x: 0,
            stamp: None,
            read_only: false,
            is_binary: false,
            line_states: vec![LineState::initial()],
            syntax_dirty_from: 0,
            last_swap_rev: 0,
            edits_since_swap: 0,
            pending_recovery: None,
        }
    }

    /// Create a tab loaded from standard input (`-`).
    pub fn from_stdin(raw: &str, is_binary: bool) -> Self {
        let mut buffer = TextBuffer::from_raw_str(raw);
        buffer.mark_dirty();
        let first = buffer.line_text(0);
        let language = Language::detect(None, Some(&first));
        Self {
            buffer,
            path: None,
            title: String::from("[stdin]"),
            language,
            cursor: 0,
            anchor: None,
            desired_col: None,
            scroll_line: 0,
            scroll_subrow: 0,
            scroll_x: 0,
            stamp: None,
            read_only: is_binary,
            is_binary,
            line_states: vec![LineState::initial()],
            syntax_dirty_from: 0,
            last_swap_rev: 0,
            edits_since_swap: 0,
            pending_recovery: None,
        }
    }

    /// Open a file path from disk into a tab, optionally jumping to 1-based `(line, col)`.
    pub fn open_file(
        file_path: &str,
        goto_line: Option<usize>,
        goto_col: Option<usize>,
    ) -> Result<Self, Errno> {
        let loaded = storage::load_file(file_path)?;
        let title = path::file_name(file_path)
            .map(String::from)
            .unwrap_or_else(|| String::from(file_path));
        let first = loaded.buffer.line_text(0);
        let language = Language::detect(Some(file_path), Some(&first));
        let swap = storage::find_swap(file_path);
        let rev = loaded.buffer.revision();
        let mut tab = Self {
            buffer: loaded.buffer,
            path: Some(String::from(file_path)),
            title,
            language,
            cursor: 0,
            anchor: None,
            desired_col: None,
            scroll_line: 0,
            scroll_subrow: 0,
            scroll_x: 0,
            stamp: loaded.stamp,
            read_only: loaded.is_binary,
            is_binary: loaded.is_binary,
            line_states: vec![LineState::initial()],
            syntax_dirty_from: 0,
            last_swap_rev: rev,
            edits_since_swap: 0,
            pending_recovery: swap,
        };
        if let Some(line1) = goto_line {
            tab.goto_line_col(line1, goto_col.unwrap_or(1));
        }
        Ok(tab)
    }

    /// Jump cursor to 1-based `(line, col)` where `col` counts Unicode characters.
    pub fn goto_line_col(&mut self, line1: usize, col1: usize) {
        let line_idx = line1
            .saturating_sub(1)
            .min(self.buffer.line_count().saturating_sub(1));
        let (start, end) = self.buffer.line_range(line_idx);
        let line_text = self.buffer.slice(start, end);
        let target_chars = col1.saturating_sub(1);
        let mut byte_col = line_text.len();
        for (idx, (b, _)) in line_text.char_indices().enumerate() {
            if idx == target_chars {
                byte_col = b;
                break;
            }
        }
        self.cursor = start + byte_col;
        self.anchor = None;
        self.desired_col = None;
    }

    /// Ordered selection range `(start, end)` if non-empty.
    pub fn selection_range(&self) -> Option<(usize, usize)> {
        let a = self.anchor?;
        if a == self.cursor {
            None
        } else if a < self.cursor {
            Some((a, self.cursor))
        } else {
            Some((self.cursor, a))
        }
    }

    /// Mark syntax cache dirty starting at `line_idx`.
    fn invalidate_syntax_from(&mut self, line_idx: usize) {
        self.syntax_dirty_from = self.syntax_dirty_from.min(line_idx);
    }

    /// Compute the [`LineState`] at the start of `target_line` lazily.
    fn syntax_state_for(&mut self, target_line: usize) -> LineState {
        if self.language == Language::Plain {
            return LineState::initial();
        }
        let total = self.buffer.line_count();
        let target = target_line.min(total.saturating_sub(1));
        if self.line_states.len() <= target {
            // Avoid lexing millions of lines when jumping deep into a huge file.
            if target.saturating_sub(self.line_states.len()) > SYNTAX_LOOKBACK_LINES * 4 {
                let start = target.saturating_sub(SYNTAX_LOOKBACK_LINES);
                let mut state = LineState::initial();
                let mut toks = Vec::new();
                for li in start..target {
                    let line = self.buffer.line_text(li);
                    state = tokenize_line(self.language, &line, state, &mut toks);
                }
                return state;
            }
            self.line_states.resize(target + 1, LineState::initial());
        }
        if self.syntax_dirty_from > target {
            return self.line_states[target];
        }
        let start = self.syntax_dirty_from;
        let mut state = if start == 0 {
            LineState::initial()
        } else {
            self.line_states.get(start).copied().unwrap_or_default()
        };
        let mut toks = Vec::new();
        for li in start..target {
            let line = self.buffer.line_text(li);
            let next_state = tokenize_line(self.language, &line, state, &mut toks);
            if li + 1 < self.line_states.len() {
                self.line_states[li + 1] = next_state;
            }
            state = next_state;
        }
        self.syntax_dirty_from = target;
        state
    }
}

/// Visual segment of one buffer line mapped onto one terminal row.
#[derive(Clone, Debug)]
struct RenderedRow {
    line_idx: usize,
    byte_start: usize,
    byte_end: usize,
    scroll_x: usize,
}

/// Clickable tab rectangle on row 0.
#[derive(Clone, Copy, Debug)]
struct TabHit {
    tab_idx: usize,
    col_start: usize,
    col_end: usize,
}

/// Command entry shown in the `Ctrl-P` command palette.
#[derive(Clone, Copy)]
struct PaletteCommand {
    id: CommandId,
    label: &'static str,
    shortcut: &'static str,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CommandId {
    Save,
    SaveAs,
    Open,
    NewTab,
    CloseTab,
    NextTab,
    PrevTab,
    Undo,
    Redo,
    Cut,
    Copy,
    Paste,
    Find,
    Replace,
    GoToLine,
    SelectAll,
    DuplicateLine,
    ToggleComment,
    MoveLineUp,
    MoveLineDown,
    ToggleWrap,
    ToggleLineNumbers,
    ToggleLineEnding,
    ToggleReadOnly,
    Help,
    Quit,
}

const PALETTE_COMMANDS: &[PaletteCommand] = &[
    PaletteCommand {
        id: CommandId::Save,
        label: "Save file",
        shortcut: "Ctrl-S",
    },
    PaletteCommand {
        id: CommandId::SaveAs,
        label: "Save file as",
        shortcut: "",
    },
    PaletteCommand {
        id: CommandId::Open,
        label: "Open file in new tab",
        shortcut: "Ctrl-O",
    },
    PaletteCommand {
        id: CommandId::NewTab,
        label: "New tab",
        shortcut: "Ctrl-N",
    },
    PaletteCommand {
        id: CommandId::CloseTab,
        label: "Close tab",
        shortcut: "Ctrl-W",
    },
    PaletteCommand {
        id: CommandId::NextTab,
        label: "Next tab",
        shortcut: "Alt-Right",
    },
    PaletteCommand {
        id: CommandId::PrevTab,
        label: "Previous tab",
        shortcut: "Alt-Left",
    },
    PaletteCommand {
        id: CommandId::Undo,
        label: "Undo",
        shortcut: "Ctrl-Z",
    },
    PaletteCommand {
        id: CommandId::Redo,
        label: "Redo",
        shortcut: "Ctrl-Y",
    },
    PaletteCommand {
        id: CommandId::Cut,
        label: "Cut selection or line",
        shortcut: "Ctrl-X",
    },
    PaletteCommand {
        id: CommandId::Copy,
        label: "Copy selection or line",
        shortcut: "Ctrl-C",
    },
    PaletteCommand {
        id: CommandId::Paste,
        label: "Paste clipboard",
        shortcut: "Ctrl-V",
    },
    PaletteCommand {
        id: CommandId::Find,
        label: "Find text",
        shortcut: "Ctrl-F",
    },
    PaletteCommand {
        id: CommandId::Replace,
        label: "Find and replace",
        shortcut: "Ctrl-R",
    },
    PaletteCommand {
        id: CommandId::GoToLine,
        label: "Go to line",
        shortcut: "Ctrl-G",
    },
    PaletteCommand {
        id: CommandId::SelectAll,
        label: "Select all",
        shortcut: "Ctrl-A",
    },
    PaletteCommand {
        id: CommandId::DuplicateLine,
        label: "Duplicate line or selection",
        shortcut: "Ctrl-D",
    },
    PaletteCommand {
        id: CommandId::ToggleComment,
        label: "Toggle line comment",
        shortcut: "Ctrl-/",
    },
    PaletteCommand {
        id: CommandId::MoveLineUp,
        label: "Move line up",
        shortcut: "Alt-Up",
    },
    PaletteCommand {
        id: CommandId::MoveLineDown,
        label: "Move line down",
        shortcut: "Alt-Down",
    },
    PaletteCommand {
        id: CommandId::ToggleWrap,
        label: "Toggle soft wrap",
        shortcut: "Alt-W",
    },
    PaletteCommand {
        id: CommandId::ToggleLineNumbers,
        label: "Toggle line numbers",
        shortcut: "Alt-L",
    },
    PaletteCommand {
        id: CommandId::ToggleLineEnding,
        label: "Switch line endings LF / CRLF",
        shortcut: "",
    },
    PaletteCommand {
        id: CommandId::ToggleReadOnly,
        label: "Toggle read-only mode",
        shortcut: "",
    },
    PaletteCommand {
        id: CommandId::Help,
        label: "Show keybindings help",
        shortcut: "F1",
    },
    PaletteCommand {
        id: CommandId::Quit,
        label: "Quit editor",
        shortcut: "Ctrl-Q",
    },
];

const HELP_LINES: &[(&str, &str)] = &[
    ("Ctrl-S", "Save current file"),
    ("Ctrl-Q", "Quit editor"),
    ("Ctrl-Z / Ctrl-Y", "Undo / Redo"),
    ("Ctrl-X / C / V", "Cut / Copy / Paste (with OSC 52)"),
    ("Ctrl-F", "Find text with live highlight"),
    ("Ctrl-R", "Replace text or regex with preview"),
    ("Ctrl-G", "Go to line or line:col"),
    ("Ctrl-A", "Select all"),
    ("Shift + Move", "Extend selection"),
    ("Ctrl + Left/Right", "Move by word"),
    ("Alt + Up/Down", "Move line or selection up/down"),
    ("Ctrl-D", "Duplicate line or selection"),
    ("Ctrl-/", "Toggle comment"),
    ("Tab / Shift-Tab", "Indent / Unindent"),
    ("Alt-W", "Toggle soft wrap"),
    ("Alt-L", "Toggle line numbers"),
    ("Ctrl-N / Ctrl-O", "New tab / Open file"),
    ("Ctrl-W", "Close tab"),
    ("Alt-Left / Right", "Switch between tabs"),
    ("Ctrl-P", "Open command palette"),
    ("F1", "Show or hide this help"),
    ("Mouse", "Click cursor, drag select, wheel scroll"),
];

/// Complete terminal text editor state.
pub struct Editor {
    /// Open document tabs (always non-empty).
    pub tabs: Vec<Tab>,
    /// Index of the active tab.
    pub active: usize,
    /// Current modal state.
    pub mode: Mode,
    /// Show line number gutter.
    pub show_line_numbers: bool,
    /// Enable soft line wrapping.
    pub soft_wrap: bool,
    /// Shared search options (regex and case sensitivity).
    pub search_options: SearchOptions,
    /// Last active search pattern (used for live highlight and F3 repeat).
    pub last_search: String,
    /// Internal clipboard contents.
    pub clipboard: String,
    /// Transient status message displayed in the status bar.
    pub status_msg: Option<(String, bool)>,
    /// Terminal rows.
    pub rows: usize,
    /// Terminal columns.
    pub cols: usize,
    /// Differential screen renderer.
    pub renderer: ScreenRenderer,
    /// Layout cache for mouse hit-testing on the last rendered frame.
    rendered_rows: Vec<RenderedRow>,
    text_top_row: usize,
    gutter_width: usize,
    tab_hits: Vec<TabHit>,
    /// Last click metadata for double/triple click word/line selection.
    last_click: Option<(u64, usize, usize, u8)>,
    /// Monotonic time in ms of the last edit for swap autosave cadence.
    last_edit_ms: u64,
    /// Keep cursor scrolled inside viewport unless user scrolled away via wheel.
    follow_cursor: bool,
    /// True when the screen needs to be redrawn.
    pub dirty: bool,
}

impl Editor {
    /// Create a new editor with the provided tabs and terminal dimensions.
    pub fn new(mut tabs: Vec<Tab>, rows: usize, cols: usize) -> Self {
        if tabs.is_empty() {
            tabs.push(Tab::empty());
        }
        let rows = rows.max(6);
        let cols = cols.max(20);
        let mut ed = Self {
            tabs,
            active: 0,
            mode: Mode::Normal,
            show_line_numbers: true,
            soft_wrap: false,
            search_options: SearchOptions {
                regex: false,
                case_sensitive: false,
            },
            last_search: String::new(),
            clipboard: String::new(),
            status_msg: None,
            rows,
            cols,
            renderer: ScreenRenderer::new(rows, cols),
            rendered_rows: Vec::new(),
            text_top_row: 0,
            gutter_width: 0,
            tab_hits: Vec::new(),
            last_click: None,
            last_edit_ms: 0,
            follow_cursor: true,
            dirty: true,
        };
        ed.check_active_tab_notices();
        ed
    }

    /// Reference to the active tab.
    pub fn tab(&self) -> &Tab {
        &self.tabs[self.active]
    }

    /// Mutable reference to the active tab.
    pub fn tab_mut(&mut self) -> &mut Tab {
        &mut self.tabs[self.active]
    }

    /// Update terminal size and request a full repaint.
    pub fn resize(&mut self, rows: usize, cols: usize) {
        self.rows = rows.max(6);
        self.cols = cols.max(20);
        self.renderer.resize(self.rows, self.cols);
        self.rendered_rows.clear();
        self.dirty = true;
    }

    /// Set a status bar message (`is_warn` uses warning contrast).
    pub fn set_status(&mut self, msg: impl Into<String>, is_warn: bool) {
        self.status_msg = Some((msg.into(), is_warn));
        self.dirty = true;
    }

    fn check_active_tab_notices(&mut self) {
        if let Some(swap) = self.tabs[self.active].pending_recovery.take() {
            self.mode = Mode::ConfirmRecovery { swap_path: swap };
            self.dirty = true;
        } else if self.tabs[self.active].is_binary {
            self.set_status("Binary file detected, opened read-only", true);
        }
    }

    /// Flush crash recovery swap files for all modified file-backed tabs.
    pub fn flush_swap_files(&mut self, force: bool, now_ms: u64) {
        for tab in &mut self.tabs {
            let Some(ref p) = tab.path else {
                continue;
            };
            if !tab.buffer.is_modified() {
                continue;
            }
            if tab.buffer.revision() == tab.last_swap_rev {
                continue;
            }
            let due = force
                || tab.edits_since_swap >= 64
                || (self.last_edit_ms > 0 && now_ms.saturating_sub(self.last_edit_ms) >= 5000);
            if due && storage::write_swap(p, &tab.buffer).is_ok() {
                tab.last_swap_rev = tab.buffer.revision();
                tab.edits_since_swap = 0;
            }
        }
    }

    /// Notify the editor that a sudo save completed and run any follow-up action.
    pub fn finish_sudo_save(
        &mut self,
        tab_index: usize,
        target_path: &str,
        after: AfterSave,
        result: Result<DiskStamp, Errno>,
    ) -> EditorAction {
        self.renderer.invalidate();
        self.rendered_rows.clear();
        self.dirty = true;
        match result {
            Ok(stamp) => {
                if let Some(tab) = self.tabs.get_mut(tab_index) {
                    let first = tab.buffer.line_text(0);
                    tab.language = Language::detect(Some(target_path), Some(&first));
                    tab.invalidate_syntax_from(0);
                    tab.path = Some(String::from(target_path));
                    tab.title = path::file_name(target_path)
                        .map(String::from)
                        .unwrap_or_else(|| String::from(target_path));
                    tab.buffer.mark_saved();
                    tab.stamp = Some(stamp);
                    tab.last_swap_rev = tab.buffer.revision();
                    tab.edits_since_swap = 0;
                    storage::remove_swap(target_path);
                }
                self.set_status(format!("Saved {target_path} with sudo"), false);
                self.complete_after_save(after)
            }
            Err(e) => {
                self.set_status(format!("Sudo save failed: {e}"), true);
                EditorAction::None
            }
        }
    }

    /// Handle one decoded input event and return any external [`EditorAction`].
    pub fn handle_event(&mut self, event: InputEvent, now_ms: u64) -> EditorAction {
        self.dirty = true;
        match event {
            InputEvent::Clipboard(text) => {
                self.clipboard = text;
                EditorAction::None
            }
            InputEvent::Paste(text) => {
                self.follow_cursor = true;
                self.handle_paste(&text, now_ms);
                self.rendered_rows.clear();
                EditorAction::None
            }
            InputEvent::Mouse(mouse) => {
                let prev_tab = self.active;
                let prev_scroll = (self.tab().scroll_line, self.tab().scroll_subrow);
                self.handle_mouse(mouse, now_ms);
                if self.active != prev_tab
                    || (self.tab().scroll_line, self.tab().scroll_subrow) != prev_scroll
                {
                    self.rendered_rows.clear();
                }
                EditorAction::None
            }
            InputEvent::Key(key) => {
                self.follow_cursor = true;
                let action = self.handle_key(key, now_ms);
                self.rendered_rows.clear();
                action
            }
        }
    }

    fn handle_paste(&mut self, text: &str, now_ms: u64) {
        if text.is_empty() {
            return;
        }
        match &mut self.mode {
            Mode::Normal => {
                self.insert_text_raw(text, EditKind::Atomic, now_ms);
            }
            Mode::Find { query, .. } => {
                let first = text.lines().next().unwrap_or("");
                query.push_str(first);
                self.update_live_find();
            }
            Mode::ReplaceFind { query, .. } => {
                let first = text.lines().next().unwrap_or("");
                query.push_str(first);
                self.update_replace_find();
            }
            Mode::ReplaceWith { replacement, .. } => {
                let first = text.lines().next().unwrap_or("");
                replacement.push_str(first);
            }
            Mode::GoToLine { input } | Mode::SaveAs { input, .. } | Mode::OpenFile { input } => {
                let first = text.lines().next().unwrap_or("");
                input.push_str(first);
            }
            Mode::Palette { query, selected } => {
                let first = text.lines().next().unwrap_or("");
                query.push_str(first);
                *selected = 0;
            }
            _ => {}
        }
    }

    fn handle_mouse(&mut self, mouse: MouseEvent, now_ms: u64) {
        if !matches!(self.mode, Mode::Normal | Mode::Help { .. }) {
            return;
        }
        if let Mode::Help { scroll } = &mut self.mode {
            match mouse.action {
                MouseAction::WheelUp => *scroll = scroll.saturating_sub(2),
                MouseAction::WheelDown => {
                    *scroll = (*scroll + 2).min(HELP_LINES.len().saturating_sub(1));
                }
                MouseAction::LeftDown => self.mode = Mode::Normal,
                _ => {}
            }
            return;
        }

        // Click on the tab bar switches tabs.
        if self.text_top_row > 0 && mouse.row == 0 && mouse.action == MouseAction::LeftDown {
            for hit in &self.tab_hits {
                if mouse.col >= hit.col_start && mouse.col < hit.col_end {
                    self.active = hit.tab_idx;
                    self.check_active_tab_notices();
                    return;
                }
            }
            return;
        }

        match mouse.action {
            MouseAction::WheelUp => {
                self.follow_cursor = false;
                let tab = self.tab_mut();
                tab.scroll_line = tab.scroll_line.saturating_sub(WHEEL_SCROLL_LINES);
                tab.scroll_subrow = 0;
                return;
            }
            MouseAction::WheelDown => {
                self.follow_cursor = false;
                let max_line = self.tab().buffer.line_count().saturating_sub(1);
                let tab = self.tab_mut();
                tab.scroll_line = (tab.scroll_line + WHEEL_SCROLL_LINES).min(max_line);
                tab.scroll_subrow = 0;
                return;
            }
            _ => {}
        }

        if let Some(offset) = self.screen_to_offset(mouse.row, mouse.col) {
            match mouse.action {
                MouseAction::LeftDown => {
                    let clicks = match self.last_click {
                        Some((t, r, c, count))
                            if now_ms.saturating_sub(t) <= 450
                                && r == mouse.row
                                && c == mouse.col =>
                        {
                            (count % 3) + 1
                        }
                        _ => 1,
                    };
                    self.last_click = Some((now_ms, mouse.row, mouse.col, clicks));
                    if mouse.mods.shift {
                        let tab = self.tab_mut();
                        if tab.anchor.is_none() {
                            tab.anchor = Some(tab.cursor);
                        }
                        tab.cursor = offset;
                        tab.desired_col = None;
                    } else if clicks == 2 {
                        self.select_word_at(offset);
                    } else if clicks == 3 {
                        self.select_line_at(offset);
                    } else {
                        let tab = self.tab_mut();
                        tab.cursor = offset;
                        tab.anchor = None;
                        tab.desired_col = None;
                    }
                }
                MouseAction::LeftDrag => {
                    let tab = self.tab_mut();
                    if tab.anchor.is_none() {
                        tab.anchor = Some(tab.cursor);
                    }
                    tab.cursor = offset;
                    tab.desired_col = None;
                }
                MouseAction::Release | MouseAction::MiddleDown | MouseAction::RightDown => {}
                MouseAction::WheelUp | MouseAction::WheelDown => {}
            }
        }
    }

    fn screen_to_offset(&self, row: usize, col: usize) -> Option<usize> {
        if row < self.text_top_row {
            return None;
        }
        let rel_row = row - self.text_top_row;
        let mapped = self.rendered_rows.get(rel_row)?;
        let tab = self.tab();
        if mapped.line_idx >= tab.buffer.line_count() {
            return None;
        }
        let line_offset = tab.buffer.line_to_byte(mapped.line_idx);
        let line = tab.buffer.line_text(mapped.line_idx);
        let mut end = mapped.byte_end.min(line.len());
        while end > 0 && !line.is_char_boundary(end) {
            end -= 1;
        }
        let mut start = mapped.byte_start.min(end);
        while start > 0 && !line.is_char_boundary(start) {
            start -= 1;
        }
        let seg = &line[start..end];
        let target_vcol = col.saturating_sub(self.gutter_width) + mapped.scroll_x;
        let mut vcol = 0usize;
        let mut chosen = seg.len();
        for (b_idx, ch) in seg.char_indices() {
            let w = char_display_width(ch, vcol);
            if target_vcol < vcol + w.max(1) {
                chosen = b_idx;
                break;
            }
            vcol += w;
        }
        let offset = (line_offset + start + chosen).min(tab.buffer.len_bytes());
        Some(tab.buffer.rope().floor_char_boundary(offset))
    }

    fn select_word_at(&mut self, offset: usize) {
        let tab = self.tab_mut();
        let line_idx = tab.buffer.byte_to_line(offset);
        let (lstart, lend) = tab.buffer.line_range(line_idx);
        let line = tab.buffer.slice(lstart, lend);
        let rel = offset.saturating_sub(lstart).min(line.len());
        let mut start = rel;
        let mut end = rel;
        let is_w = |c: char| c.is_alphanumeric() || c == '_';
        for (i, c) in line[..rel].char_indices().rev() {
            if is_w(c) {
                start = i;
            } else {
                break;
            }
        }
        for (i, c) in line[rel..].char_indices() {
            if is_w(c) {
                end = rel + i + c.len_utf8();
            } else {
                break;
            }
        }
        tab.anchor = Some(lstart + start);
        tab.cursor = lstart + end;
    }

    fn select_line_at(&mut self, offset: usize) {
        let tab = self.tab_mut();
        let line_idx = tab.buffer.byte_to_line(offset);
        let (lstart, lend) = tab.buffer.line_range(line_idx);
        tab.anchor = Some(lstart);
        tab.cursor = lend;
    }

    fn handle_key(&mut self, key: KeyEvent, now_ms: u64) -> EditorAction {
        // Clear old status banner on fresh keystrokes in normal mode.
        if matches!(self.mode, Mode::Normal) {
            self.status_msg = None;
        }
        match self.mode.clone() {
            Mode::Normal => self.handle_normal_key(key, now_ms),
            Mode::Find { .. } => self.handle_find_key(key),
            Mode::ReplaceFind { .. } => self.handle_replace_find_key(key),
            Mode::ReplaceWith { .. } => self.handle_replace_with_key(key),
            Mode::ReplaceConfirm { .. } => self.handle_replace_confirm_key(key, now_ms),
            Mode::GoToLine { .. } => self.handle_goto_key(key),
            Mode::SaveAs { .. } => self.handle_save_as_key(key),
            Mode::OpenFile { .. } => self.handle_open_file_key(key),
            Mode::ConfirmQuit { close_tab_only } => {
                self.handle_confirm_quit_key(key, close_tab_only)
            }
            Mode::ConfirmOverwrite { target_path, after } => {
                self.handle_confirm_overwrite_key(key, &target_path, after)
            }
            Mode::ConfirmSudo { target_path, after } => {
                self.handle_confirm_sudo_key(key, &target_path, after)
            }
            Mode::ConfirmRecovery { swap_path } => {
                self.handle_confirm_recovery_key(key, &swap_path);
                EditorAction::None
            }
            Mode::Help { .. } => {
                self.handle_help_key(key);
                EditorAction::None
            }
            Mode::Palette { .. } => self.handle_palette_key(key, now_ms),
        }
    }

    fn handle_normal_key(&mut self, key: KeyEvent, now_ms: u64) -> EditorAction {
        match (key.code, key.mods.ctrl, key.mods.alt, key.mods.shift) {
            (KeyCode::F(1), false, false, false) => {
                self.mode = Mode::Help { scroll: 0 };
                return EditorAction::None;
            }
            (KeyCode::Char('s'), true, false, false) => return self.try_save(AfterSave::Stay),
            (KeyCode::Char('q'), true, false, false) => return self.request_quit(),
            (KeyCode::Char('w'), true, false, false) => return self.request_close_tab(),
            (KeyCode::Char('n') | KeyCode::Char('t'), true, false, false) => {
                self.new_tab();
                return EditorAction::None;
            }
            (KeyCode::Char('o'), true, false, false) => {
                self.mode = Mode::OpenFile {
                    input: String::new(),
                };
                return EditorAction::None;
            }
            (KeyCode::Char('p'), true, false, false) => {
                self.mode = Mode::Palette {
                    query: String::new(),
                    selected: 0,
                };
                return EditorAction::None;
            }
            (KeyCode::Char('z'), true, false, false) => {
                self.undo();
                return EditorAction::None;
            }
            (KeyCode::Char('y'), true, false, false)
            | (KeyCode::Char('z'), true, false, true)
            | (KeyCode::Char('Z'), true, false, _) => {
                self.redo();
                return EditorAction::None;
            }
            (KeyCode::Char('c'), true, false, false) => return self.copy_selection(),
            (KeyCode::Char('x'), true, false, false) => return self.cut_selection(now_ms),
            (KeyCode::Char('v'), true, false, false) => {
                let clip = self.clipboard.clone();
                if !clip.is_empty() {
                    self.insert_text_raw(&clip, EditKind::Atomic, now_ms);
                }
                return EditorAction::None;
            }
            (KeyCode::Char('f'), true, false, false) => {
                let origin = self.tab().cursor;
                let seed = self
                    .selected_single_line()
                    .unwrap_or_else(|| self.last_search.clone());
                self.mode = Mode::Find {
                    query: seed,
                    origin,
                    error: None,
                };
                self.update_live_find();
                return EditorAction::None;
            }
            (KeyCode::F(3), false, false, false) => {
                self.repeat_search(true);
                return EditorAction::None;
            }
            (KeyCode::F(3), false, false, true) => {
                self.repeat_search(false);
                return EditorAction::None;
            }
            (KeyCode::Char('r'), true, false, false) => {
                let seed = self
                    .selected_single_line()
                    .unwrap_or_else(|| self.last_search.clone());
                self.mode = Mode::ReplaceFind {
                    query: seed,
                    error: None,
                };
                self.update_replace_find();
                return EditorAction::None;
            }
            (KeyCode::Char('g'), true, false, false) => {
                self.mode = Mode::GoToLine {
                    input: String::new(),
                };
                return EditorAction::None;
            }
            (KeyCode::Char('a'), true, false, false) => {
                let len = self.tab().buffer.len_bytes();
                let tab = self.tab_mut();
                tab.anchor = Some(0);
                tab.cursor = len;
                tab.desired_col = None;
                return EditorAction::None;
            }
            (KeyCode::Char('d'), true, false, false) => {
                self.duplicate_line_or_selection(now_ms);
                return EditorAction::None;
            }
            (KeyCode::Char('/'), true, false, false) => {
                self.toggle_comment(now_ms);
                return EditorAction::None;
            }
            (KeyCode::Up, false, true, false) => {
                self.move_lines_vertical(-1, now_ms);
                return EditorAction::None;
            }
            (KeyCode::Down, false, true, false) => {
                self.move_lines_vertical(1, now_ms);
                return EditorAction::None;
            }
            (KeyCode::Left, false, true, false) | (KeyCode::PageUp, true, false, false) => {
                self.switch_tab(-1);
                return EditorAction::None;
            }
            (KeyCode::Right, false, true, false) | (KeyCode::PageDown, true, false, false) => {
                self.switch_tab(1);
                return EditorAction::None;
            }
            (KeyCode::Char('w') | KeyCode::Char('W'), false, true, _) => {
                self.soft_wrap = !self.soft_wrap;
                self.tab_mut().scroll_x = 0;
                self.tab_mut().scroll_subrow = 0;
                let state = if self.soft_wrap { "on" } else { "off" };
                self.set_status(format!("Soft wrap {state}"), false);
                return EditorAction::None;
            }
            (KeyCode::Char('l') | KeyCode::Char('L'), false, true, _) => {
                self.show_line_numbers = !self.show_line_numbers;
                let state = if self.show_line_numbers { "on" } else { "off" };
                self.set_status(format!("Line numbers {state}"), false);
                return EditorAction::None;
            }
            (KeyCode::Escape, false, false, false) => {
                self.tab_mut().anchor = None;
                self.last_search.clear();
                return EditorAction::None;
            }
            // Navigation with optional Shift selection and Ctrl word motion.
            (KeyCode::Left, ctrl, false, shift) => {
                self.move_horizontal(-1, ctrl, shift);
                return EditorAction::None;
            }
            (KeyCode::Right, ctrl, false, shift) => {
                self.move_horizontal(1, ctrl, shift);
                return EditorAction::None;
            }
            (KeyCode::Up, false, false, shift) => {
                self.move_vertical(-1, shift);
                return EditorAction::None;
            }
            (KeyCode::Down, false, false, shift) => {
                self.move_vertical(1, shift);
                return EditorAction::None;
            }
            (KeyCode::Home, ctrl, false, shift) => {
                self.move_home(ctrl, shift);
                return EditorAction::None;
            }
            (KeyCode::End, ctrl, false, shift) => {
                self.move_end(ctrl, shift);
                return EditorAction::None;
            }
            (KeyCode::PageUp, false, false, shift) => {
                let page = self.viewport_rows().saturating_sub(1).max(1) as isize;
                self.move_vertical(-page, shift);
                return EditorAction::None;
            }
            (KeyCode::PageDown, false, false, shift) => {
                let page = self.viewport_rows().saturating_sub(1).max(1) as isize;
                self.move_vertical(page, shift);
                return EditorAction::None;
            }
            // Editing keys.
            (KeyCode::Tab, false, false, false) => {
                self.indent_action(now_ms);
                return EditorAction::None;
            }
            (KeyCode::Tab, false, false, true) => {
                self.unindent_action(now_ms);
                return EditorAction::None;
            }
            (KeyCode::Enter, false, false, _) => {
                self.insert_newline_autoindent(now_ms);
                return EditorAction::None;
            }
            (KeyCode::Backspace, ctrl, false, _) => {
                self.backspace(ctrl, now_ms);
                return EditorAction::None;
            }
            (KeyCode::Delete, ctrl, false, _) => {
                self.delete_forward(ctrl, now_ms);
                return EditorAction::None;
            }
            (KeyCode::Char(ch), false, false, _) => {
                let mut buf = [0u8; 4];
                let s = ch.encode_utf8(&mut buf);
                let kind = if ch == ' ' {
                    EditKind::InsertSpace
                } else {
                    EditKind::InsertWord
                };
                self.insert_text_raw(s, kind, now_ms);
                return EditorAction::None;
            }
            _ => {}
        }
        EditorAction::None
    }

    fn execute_palette_command(&mut self, id: CommandId, now_ms: u64) -> EditorAction {
        match id {
            CommandId::Save => self.try_save(AfterSave::Stay),
            CommandId::SaveAs => {
                let current = self.tab().path.clone().unwrap_or_default();
                self.mode = Mode::SaveAs {
                    input: current,
                    after: AfterSave::Stay,
                };
                EditorAction::None
            }
            CommandId::Open => {
                self.mode = Mode::OpenFile {
                    input: String::new(),
                };
                EditorAction::None
            }
            CommandId::NewTab => {
                self.new_tab();
                EditorAction::None
            }
            CommandId::CloseTab => self.request_close_tab(),
            CommandId::NextTab => {
                self.switch_tab(1);
                EditorAction::None
            }
            CommandId::PrevTab => {
                self.switch_tab(-1);
                EditorAction::None
            }
            CommandId::Undo => {
                self.undo();
                EditorAction::None
            }
            CommandId::Redo => {
                self.redo();
                EditorAction::None
            }
            CommandId::Cut => self.cut_selection(now_ms),
            CommandId::Copy => self.copy_selection(),
            CommandId::Paste => {
                let clip = self.clipboard.clone();
                if !clip.is_empty() {
                    self.insert_text_raw(&clip, EditKind::Atomic, now_ms);
                }
                EditorAction::None
            }
            CommandId::Find => {
                let origin = self.tab().cursor;
                self.mode = Mode::Find {
                    query: self.last_search.clone(),
                    origin,
                    error: None,
                };
                self.update_live_find();
                EditorAction::None
            }
            CommandId::Replace => {
                self.mode = Mode::ReplaceFind {
                    query: self.last_search.clone(),
                    error: None,
                };
                self.update_replace_find();
                EditorAction::None
            }
            CommandId::GoToLine => {
                self.mode = Mode::GoToLine {
                    input: String::new(),
                };
                EditorAction::None
            }
            CommandId::SelectAll => {
                let len = self.tab().buffer.len_bytes();
                let tab = self.tab_mut();
                tab.anchor = Some(0);
                tab.cursor = len;
                EditorAction::None
            }
            CommandId::DuplicateLine => {
                self.duplicate_line_or_selection(now_ms);
                EditorAction::None
            }
            CommandId::ToggleComment => {
                self.toggle_comment(now_ms);
                EditorAction::None
            }
            CommandId::MoveLineUp => {
                self.move_lines_vertical(-1, now_ms);
                EditorAction::None
            }
            CommandId::MoveLineDown => {
                self.move_lines_vertical(1, now_ms);
                EditorAction::None
            }
            CommandId::ToggleWrap => {
                self.soft_wrap = !self.soft_wrap;
                self.tab_mut().scroll_x = 0;
                self.tab_mut().scroll_subrow = 0;
                let s = if self.soft_wrap { "on" } else { "off" };
                self.set_status(format!("Soft wrap {s}"), false);
                EditorAction::None
            }
            CommandId::ToggleLineNumbers => {
                self.show_line_numbers = !self.show_line_numbers;
                let s = if self.show_line_numbers { "on" } else { "off" };
                self.set_status(format!("Line numbers {s}"), false);
                EditorAction::None
            }
            CommandId::ToggleLineEnding => {
                let next = match self.tab().buffer.line_ending() {
                    LineEnding::Lf => LineEnding::Crlf,
                    LineEnding::Crlf => LineEnding::Lf,
                };
                self.tab_mut().buffer.set_line_ending(next);
                self.set_status(format!("Line endings set to {}", next.label()), false);
                EditorAction::None
            }
            CommandId::ToggleReadOnly => {
                let ro = !self.tab().read_only;
                self.tab_mut().read_only = ro;
                let s = if ro { "on" } else { "off" };
                self.set_status(format!("Read-only mode {s}"), false);
                EditorAction::None
            }
            CommandId::Help => {
                self.mode = Mode::Help { scroll: 0 };
                EditorAction::None
            }
            CommandId::Quit => self.request_quit(),
        }
    }

    fn selected_single_line(&self) -> Option<String> {
        let (s, e) = self.tab().selection_range()?;
        if e - s > 200 {
            return None;
        }
        let text = self.tab().buffer.slice(s, e);
        (!text.contains('\n')).then_some(text)
    }

    fn guard_writable(&mut self) -> bool {
        if self.tab().read_only {
            self.set_status("Buffer is read-only", true);
            return false;
        }
        true
    }

    fn insert_text_raw(&mut self, text: &str, kind: EditKind, now_ms: u64) {
        if !self.guard_writable() {
            return;
        }
        let tab = self.tab_mut();
        let before_cursor = tab.cursor;
        let before_anchor = tab.anchor;
        let (s, e) = tab.selection_range().unwrap_or((tab.cursor, tab.cursor));
        let edit_line = tab.buffer.byte_to_line(s);
        let new_pos = tab.buffer.replace_range(
            s,
            e,
            text,
            kind,
            before_cursor,
            before_anchor,
            s + text.len(),
            None,
            now_ms,
        );
        tab.cursor = new_pos;
        tab.anchor = None;
        tab.desired_col = None;
        tab.invalidate_syntax_from(edit_line);
        tab.edits_since_swap += 1;
        self.last_edit_ms = now_ms;
    }

    fn insert_newline_autoindent(&mut self, now_ms: u64) {
        if !self.guard_writable() {
            return;
        }
        let (s, _) = self
            .tab()
            .selection_range()
            .unwrap_or((self.tab().cursor, self.tab().cursor));
        let line_idx = self.tab().buffer.byte_to_line(s);
        let (lstart, _) = self.tab().buffer.line_range(line_idx);
        let before_cursor_line = self.tab().buffer.slice(lstart, s);
        let leading: String = before_cursor_line
            .chars()
            .take_while(|&c| c == ' ' || c == '\t')
            .collect();
        let mut insert = String::with_capacity(1 + leading.len() + 4);
        insert.push('\n');
        insert.push_str(&leading);
        let trimmed = before_cursor_line.trim_end();
        if self.tab().language != Language::Plain
            && trimmed
                .chars()
                .last()
                .is_some_and(|c| matches!(c, '{' | '(' | '[' | ':'))
        {
            if leading.starts_with('\t') {
                insert.push('\t');
            } else {
                insert.push_str("    ");
            }
        }
        self.insert_text_raw(&insert, EditKind::Atomic, now_ms);
    }

    fn backspace(&mut self, by_word: bool, now_ms: u64) {
        if !self.guard_writable() {
            return;
        }
        let tab = self.tab_mut();
        let before_cursor = tab.cursor;
        let before_anchor = tab.anchor;
        let (s, e) = if let Some(sel) = tab.selection_range() {
            sel
        } else if tab.cursor == 0 {
            return;
        } else if by_word {
            (prev_word_boundary(&tab.buffer, tab.cursor), tab.cursor)
        } else {
            (tab.buffer.rope().prev_char_boundary(tab.cursor), tab.cursor)
        };
        let edit_line = tab.buffer.byte_to_line(s);
        let kind = if !by_word && before_anchor.is_none() {
            EditKind::DeleteChar
        } else {
            EditKind::Atomic
        };
        tab.buffer.replace_range(
            s,
            e,
            "",
            kind,
            before_cursor,
            before_anchor,
            s,
            None,
            now_ms,
        );
        tab.cursor = s;
        tab.anchor = None;
        tab.desired_col = None;
        tab.invalidate_syntax_from(edit_line);
        tab.edits_since_swap += 1;
        self.last_edit_ms = now_ms;
    }

    fn delete_forward(&mut self, by_word: bool, now_ms: u64) {
        if !self.guard_writable() {
            return;
        }
        let tab = self.tab_mut();
        let before_cursor = tab.cursor;
        let before_anchor = tab.anchor;
        let len = tab.buffer.len_bytes();
        let (s, e) = if let Some(sel) = tab.selection_range() {
            sel
        } else if tab.cursor >= len {
            return;
        } else if by_word {
            (tab.cursor, next_word_boundary(&tab.buffer, tab.cursor))
        } else {
            (tab.cursor, tab.buffer.rope().next_char_boundary(tab.cursor))
        };
        let edit_line = tab.buffer.byte_to_line(s);
        let kind = if !by_word && before_anchor.is_none() {
            EditKind::DeleteChar
        } else {
            EditKind::Atomic
        };
        tab.buffer.replace_range(
            s,
            e,
            "",
            kind,
            before_cursor,
            before_anchor,
            s,
            None,
            now_ms,
        );
        tab.cursor = s;
        tab.anchor = None;
        tab.desired_col = None;
        tab.invalidate_syntax_from(edit_line);
        tab.edits_since_swap += 1;
        self.last_edit_ms = now_ms;
    }

    fn undo(&mut self) {
        if !self.guard_writable() {
            return;
        }
        let tab = self.tab_mut();
        if let Some((cursor, anchor)) = tab.buffer.undo() {
            tab.cursor = cursor;
            tab.anchor = anchor;
            tab.desired_col = None;
            tab.invalidate_syntax_from(0);
        } else {
            self.set_status("Nothing to undo", false);
        }
    }

    fn redo(&mut self) {
        if !self.guard_writable() {
            return;
        }
        let tab = self.tab_mut();
        if let Some((cursor, anchor)) = tab.buffer.redo() {
            tab.cursor = cursor;
            tab.anchor = anchor;
            tab.desired_col = None;
            tab.invalidate_syntax_from(0);
        } else {
            self.set_status("Nothing to redo", false);
        }
    }

    fn copy_selection(&mut self) -> EditorAction {
        let tab = self.tab();
        let text = if let Some((s, e)) = tab.selection_range() {
            tab.buffer.slice(s, e)
        } else {
            let line = tab.buffer.byte_to_line(tab.cursor);
            let mut t = tab.buffer.line_text(line);
            t.push('\n');
            t
        };
        self.clipboard = text.clone();
        self.set_status(format!("Copied {} bytes", text.len()), false);
        let mut osc_limit = text.len().min(crate::screen::MAX_OSC52_BYTES);
        while osc_limit > 0 && !text.is_char_boundary(osc_limit) {
            osc_limit -= 1;
        }
        EditorAction::CopyOsc52(String::from(&text[..osc_limit]))
    }

    fn cut_selection(&mut self, now_ms: u64) -> EditorAction {
        if !self.guard_writable() {
            return EditorAction::None;
        }
        let (s, e) = if let Some(sel) = self.tab().selection_range() {
            sel
        } else {
            let line = self.tab().buffer.byte_to_line(self.tab().cursor);
            let (ls, le) = self.tab().buffer.line_range(line);
            let end = if le < self.tab().buffer.len_bytes() {
                le + 1
            } else {
                le
            };
            (ls, end)
        };
        if s == e {
            return EditorAction::None;
        }
        let text = self.tab().buffer.slice(s, e);
        self.clipboard = text.clone();
        let tab = self.tab_mut();
        let before_cursor = tab.cursor;
        let before_anchor = tab.anchor;
        let edit_line = tab.buffer.byte_to_line(s);
        tab.buffer.replace_range(
            s,
            e,
            "",
            EditKind::Atomic,
            before_cursor,
            before_anchor,
            s,
            None,
            now_ms,
        );
        tab.cursor = s;
        tab.anchor = None;
        tab.desired_col = None;
        tab.invalidate_syntax_from(edit_line);
        tab.edits_since_swap += 1;
        self.last_edit_ms = now_ms;
        self.set_status(format!("Cut {} bytes", text.len()), false);
        EditorAction::CopyOsc52(text)
    }

    fn duplicate_line_or_selection(&mut self, now_ms: u64) {
        if !self.guard_writable() {
            return;
        }
        if let Some((s, e)) = self.tab().selection_range() {
            let text = self.tab().buffer.slice(s, e);
            let tab = self.tab_mut();
            let before_cursor = tab.cursor;
            let before_anchor = tab.anchor;
            let edit_line = tab.buffer.byte_to_line(e);
            tab.buffer.replace_range(
                e,
                e,
                &text,
                EditKind::Atomic,
                before_cursor,
                before_anchor,
                e + text.len(),
                Some(e),
                now_ms,
            );
            tab.anchor = Some(e);
            tab.cursor = e + text.len();
            tab.invalidate_syntax_from(edit_line);
            tab.edits_since_swap += 1;
            self.last_edit_ms = now_ms;
            return;
        }
        let line_idx = self.tab().buffer.byte_to_line(self.tab().cursor);
        let (ls, le) = self.tab().buffer.line_range(line_idx);
        let line_text = self.tab().buffer.slice(ls, le);
        let col_offset = self.tab().cursor.saturating_sub(ls);
        let mut insert = String::with_capacity(line_text.len() + 1);
        insert.push('\n');
        insert.push_str(&line_text);
        let new_cursor = le + 1 + col_offset;
        let tab = self.tab_mut();
        let before_cursor = tab.cursor;
        tab.buffer.replace_range(
            le,
            le,
            &insert,
            EditKind::Atomic,
            before_cursor,
            None,
            new_cursor,
            None,
            now_ms,
        );
        tab.cursor = new_cursor;
        tab.anchor = None;
        tab.invalidate_syntax_from(line_idx);
        tab.edits_since_swap += 1;
        self.last_edit_ms = now_ms;
    }

    fn selected_line_span(&self) -> (usize, usize) {
        let tab = self.tab();
        if let Some((s, e)) = tab.selection_range() {
            let first = tab.buffer.byte_to_line(s);
            let mut last = tab.buffer.byte_to_line(e);
            // If selection ends cleanly at column 0 of a later line, exclude that line.
            if last > first && e == tab.buffer.line_to_byte(last) {
                last -= 1;
            }
            (first, last)
        } else {
            let line = tab.buffer.byte_to_line(tab.cursor);
            (line, line)
        }
    }

    fn indent_action(&mut self, now_ms: u64) {
        if !self.guard_writable() {
            return;
        }
        let (first, last) = self.selected_line_span();
        if first == last && self.tab().selection_range().is_none() {
            let (ls, _) = self.tab().buffer.line_range(first);
            let before = self.tab().buffer.slice(ls, self.tab().cursor);
            let vcol = visual_width_of(&before);
            let spaces = TAB_WIDTH - (vcol % TAB_WIDTH);
            let pad = &"    "[..spaces];
            self.insert_text_raw(pad, EditKind::InsertSpace, now_ms);
            return;
        }
        let tab = self.tab_mut();
        let before_cursor = tab.cursor;
        let before_anchor = tab.anchor;
        tab.buffer.begin_group(before_cursor, before_anchor, now_ms);
        let mut cursor = before_cursor;
        let mut anchor = before_anchor;
        for line_idx in (first..=last).rev() {
            let ls = tab.buffer.line_to_byte(line_idx);
            tab.buffer.replace_range(
                ls,
                ls,
                "    ",
                EditKind::Atomic,
                cursor,
                anchor,
                cursor,
                anchor,
                now_ms,
            );
            if cursor >= ls {
                cursor += 4;
            }
            if let Some(a) = &mut anchor
                && *a >= ls
            {
                *a += 4;
            }
        }
        tab.cursor = cursor;
        tab.anchor = anchor;
        tab.buffer.end_group(cursor, anchor);
        tab.invalidate_syntax_from(first);
        tab.edits_since_swap += 1;
        self.last_edit_ms = now_ms;
    }

    fn unindent_action(&mut self, now_ms: u64) {
        if !self.guard_writable() {
            return;
        }
        let (first, last) = self.selected_line_span();
        let tab = self.tab_mut();
        let before_cursor = tab.cursor;
        let before_anchor = tab.anchor;
        tab.buffer.begin_group(before_cursor, before_anchor, now_ms);
        let mut cursor = before_cursor;
        let mut anchor = before_anchor;
        for line_idx in (first..=last).rev() {
            let ls = tab.buffer.line_to_byte(line_idx);
            let text = tab.buffer.line_text(line_idx);
            let remove = if text.starts_with('\t') {
                1
            } else {
                text.bytes()
                    .take(TAB_WIDTH)
                    .take_while(|&b| b == b' ')
                    .count()
            };
            if remove == 0 {
                continue;
            }
            tab.buffer.replace_range(
                ls,
                ls + remove,
                "",
                EditKind::Atomic,
                cursor,
                anchor,
                cursor,
                anchor,
                now_ms,
            );
            if cursor > ls {
                cursor = cursor.saturating_sub(remove.min(cursor - ls));
            }
            if let Some(a) = &mut anchor
                && *a > ls
            {
                *a = a.saturating_sub(remove.min(*a - ls));
            }
        }
        tab.cursor = cursor;
        tab.anchor = anchor;
        tab.buffer.end_group(cursor, anchor);
        tab.invalidate_syntax_from(first);
        tab.edits_since_swap += 1;
        self.last_edit_ms = now_ms;
    }

    fn toggle_comment(&mut self, now_ms: u64) {
        if !self.guard_writable() {
            return;
        }
        let (first, last) = self.selected_line_span();
        let lang = self.tab().language;
        if let Some(prefix) = lang.line_comment().or(if lang == Language::Plain {
            Some("#")
        } else {
            None
        }) {
            let mut all_commented = true;
            let mut min_indent = usize::MAX;
            let mut any_non_empty = false;
            for li in first..=last {
                let text = self.tab().buffer.line_text(li);
                let indent = text
                    .bytes()
                    .take_while(|&b| b == b' ' || b == b'\t')
                    .count();
                let trimmed = &text[indent..];
                if trimmed.trim().is_empty() {
                    continue;
                }
                any_non_empty = true;
                min_indent = min_indent.min(indent);
                if !trimmed.starts_with(prefix) {
                    all_commented = false;
                }
            }
            if !any_non_empty {
                min_indent = 0;
                all_commented = false;
            }
            let with_space = format!("{prefix} ");
            let tab = self.tab_mut();
            let before_cursor = tab.cursor;
            let before_anchor = tab.anchor;
            tab.buffer.begin_group(before_cursor, before_anchor, now_ms);
            let mut cursor = before_cursor;
            let mut anchor = before_anchor;
            for li in (first..=last).rev() {
                let ls = tab.buffer.line_to_byte(li);
                let text = tab.buffer.line_text(li);
                let indent = text
                    .bytes()
                    .take_while(|&b| b == b' ' || b == b'\t')
                    .count();
                let trimmed = &text[indent..];
                if trimmed.trim().is_empty() && first != last {
                    continue;
                }
                if all_commented {
                    let pos = ls + indent;
                    let rm_len = if trimmed.starts_with(&with_space) {
                        with_space.len()
                    } else if trimmed.starts_with(prefix) {
                        prefix.len()
                    } else {
                        0
                    };
                    if rm_len > 0 {
                        tab.buffer.replace_range(
                            pos,
                            pos + rm_len,
                            "",
                            EditKind::Atomic,
                            cursor,
                            anchor,
                            cursor,
                            anchor,
                            now_ms,
                        );
                        if cursor > pos {
                            cursor = cursor.saturating_sub(rm_len.min(cursor - pos));
                        }
                        if let Some(a) = &mut anchor
                            && *a > pos
                        {
                            *a = a.saturating_sub(rm_len.min(*a - pos));
                        }
                    }
                } else {
                    let mut in_line = min_indent.min(text.len());
                    while in_line > 0 && !text.is_char_boundary(in_line) {
                        in_line -= 1;
                    }
                    let pos = ls + in_line;
                    tab.buffer.replace_range(
                        pos,
                        pos,
                        &with_space,
                        EditKind::Atomic,
                        cursor,
                        anchor,
                        cursor,
                        anchor,
                        now_ms,
                    );
                    if cursor >= pos {
                        cursor += with_space.len();
                    }
                    if let Some(a) = &mut anchor
                        && *a >= pos
                    {
                        *a += with_space.len();
                    }
                }
            }
            tab.cursor = cursor;
            tab.anchor = anchor;
            tab.buffer.end_group(cursor, anchor);
            tab.invalidate_syntax_from(first);
            tab.edits_since_swap += 1;
            self.last_edit_ms = now_ms;
        } else if let Some((open, close)) = lang.block_comment() {
            let tab = self.tab_mut();
            let (ls, le) = tab.buffer.line_range(first);
            let text = tab.buffer.slice(ls, le);
            let trimmed = text.trim();
            let before_cursor = tab.cursor;
            let before_anchor = tab.anchor;
            let new_text = if let Some(inner) = trimmed
                .strip_prefix(open)
                .and_then(|s| s.strip_suffix(close))
            {
                let indent = &text[..text.len() - text.trim_start().len()];
                format!("{indent}{}", inner.trim())
            } else {
                let indent = &text[..text.len() - text.trim_start().len()];
                format!("{indent}{open} {} {close}", text.trim())
            };
            let new_cursor = ls + new_text.len();
            tab.buffer.replace_range(
                ls,
                le,
                &new_text,
                EditKind::Atomic,
                before_cursor,
                before_anchor,
                new_cursor,
                None,
                now_ms,
            );
            tab.cursor = new_cursor;
            tab.anchor = None;
            tab.invalidate_syntax_from(first);
            tab.edits_since_swap += 1;
            self.last_edit_ms = now_ms;
        }
    }

    fn move_lines_vertical(&mut self, delta: isize, now_ms: u64) {
        if !self.guard_writable() {
            return;
        }
        let (first, last) = self.selected_line_span();
        let total = self.tab().buffer.line_count();
        if delta < 0 {
            if first == 0 {
                return;
            }
            let swap_line = first - 1;
            let (s_start, s_end) = self.tab().buffer.line_range(swap_line);
            let (_, block_end) = self.tab().buffer.line_range(last);
            let prev_text = self.tab().buffer.slice(s_start, s_end);
            let block_text = self.tab().buffer.slice(s_end + 1, block_end);
            let mut combined = String::with_capacity(block_text.len() + 1 + prev_text.len());
            combined.push_str(&block_text);
            combined.push('\n');
            combined.push_str(&prev_text);
            let shift = prev_text.len() + 1;
            let tab = self.tab_mut();
            let before_cursor = tab.cursor;
            let before_anchor = tab.anchor;
            let new_cursor = before_cursor.saturating_sub(shift);
            let new_anchor = before_anchor.map(|a| a.saturating_sub(shift));
            tab.buffer.replace_range(
                s_start,
                block_end,
                &combined,
                EditKind::Atomic,
                before_cursor,
                before_anchor,
                new_cursor,
                new_anchor,
                now_ms,
            );
            tab.cursor = new_cursor;
            tab.anchor = new_anchor;
            tab.invalidate_syntax_from(swap_line);
            tab.edits_since_swap += 1;
            self.last_edit_ms = now_ms;
        } else {
            if last + 1 >= total {
                return;
            }
            let next_line = last + 1;
            let (block_start, block_end) = (
                self.tab().buffer.line_to_byte(first),
                self.tab().buffer.line_range(last).1,
            );
            let (n_start, n_end) = self.tab().buffer.line_range(next_line);
            let block_text = self.tab().buffer.slice(block_start, block_end);
            let next_text = self.tab().buffer.slice(n_start, n_end);
            let mut combined = String::with_capacity(next_text.len() + 1 + block_text.len());
            combined.push_str(&next_text);
            combined.push('\n');
            combined.push_str(&block_text);
            let shift = next_text.len() + 1;
            let tab = self.tab_mut();
            let before_cursor = tab.cursor;
            let before_anchor = tab.anchor;
            let new_cursor = (before_cursor + shift).min(tab.buffer.len_bytes());
            let new_anchor = before_anchor.map(|a| (a + shift).min(tab.buffer.len_bytes()));
            tab.buffer.replace_range(
                block_start,
                n_end,
                &combined,
                EditKind::Atomic,
                before_cursor,
                before_anchor,
                new_cursor,
                new_anchor,
                now_ms,
            );
            tab.cursor = new_cursor;
            tab.anchor = new_anchor;
            tab.invalidate_syntax_from(first);
            tab.edits_since_swap += 1;
            self.last_edit_ms = now_ms;
        }
    }

    fn update_selection_for_move(&mut self, extend: bool) {
        let tab = self.tab_mut();
        if extend {
            if tab.anchor.is_none() {
                tab.anchor = Some(tab.cursor);
            }
        } else {
            tab.anchor = None;
        }
    }

    fn move_horizontal(&mut self, dir: isize, by_word: bool, extend: bool) {
        if !extend
            && !by_word
            && let Some((s, e)) = self.tab().selection_range()
        {
            let tab = self.tab_mut();
            tab.cursor = if dir < 0 { s } else { e };
            tab.anchor = None;
            tab.desired_col = None;
            return;
        }
        self.update_selection_for_move(extend);
        let tab = self.tab_mut();
        tab.cursor = if dir < 0 {
            if by_word {
                prev_word_boundary(&tab.buffer, tab.cursor)
            } else {
                tab.buffer.rope().prev_char_boundary(tab.cursor)
            }
        } else if by_word {
            next_word_boundary(&tab.buffer, tab.cursor)
        } else {
            tab.buffer.rope().next_char_boundary(tab.cursor)
        };
        tab.desired_col = None;
    }

    fn move_vertical(&mut self, delta: isize, extend: bool) {
        self.update_selection_for_move(extend);
        let tab = self.tab_mut();
        let cur_line = tab.buffer.byte_to_line(tab.cursor);
        let (ls, _) = tab.buffer.line_range(cur_line);
        let vcol = tab.desired_col.unwrap_or_else(|| {
            let prefix = tab.buffer.slice(ls, tab.cursor);
            visual_width_of(&prefix)
        });
        let target_line = if delta < 0 {
            cur_line.saturating_sub(delta.unsigned_abs())
        } else {
            (cur_line + delta as usize).min(tab.buffer.line_count().saturating_sub(1))
        };
        let (tls, tle) = tab.buffer.line_range(target_line);
        let target_text = tab.buffer.slice(tls, tle);
        let byte_col = byte_offset_for_vcol(&target_text, vcol);
        tab.cursor = tls + byte_col;
        tab.desired_col = Some(vcol);
    }

    fn move_home(&mut self, to_doc_start: bool, extend: bool) {
        self.update_selection_for_move(extend);
        let tab = self.tab_mut();
        if to_doc_start {
            tab.cursor = 0;
        } else {
            let line = tab.buffer.byte_to_line(tab.cursor);
            let (ls, le) = tab.buffer.line_range(line);
            let text = tab.buffer.slice(ls, le);
            let indent = text.len() - text.trim_start().len();
            let smart = ls + indent;
            tab.cursor = if tab.cursor == smart { ls } else { smart };
        }
        tab.desired_col = None;
    }

    fn move_end(&mut self, to_doc_end: bool, extend: bool) {
        self.update_selection_for_move(extend);
        let tab = self.tab_mut();
        if to_doc_end {
            tab.cursor = tab.buffer.len_bytes();
        } else {
            let line = tab.buffer.byte_to_line(tab.cursor);
            let (_, le) = tab.buffer.line_range(line);
            tab.cursor = le;
        }
        tab.desired_col = None;
    }

    fn new_tab(&mut self) {
        self.tabs.push(Tab::empty());
        self.active = self.tabs.len() - 1;
        self.set_status("Opened new tab", false);
    }

    fn switch_tab(&mut self, delta: isize) {
        if self.tabs.len() <= 1 {
            return;
        }
        let len = self.tabs.len() as isize;
        self.active = ((self.active as isize + delta).rem_euclid(len)) as usize;
        self.check_active_tab_notices();
    }

    fn request_quit(&mut self) -> EditorAction {
        if self.tabs.iter().any(|t| t.buffer.is_modified()) {
            self.mode = Mode::ConfirmQuit {
                close_tab_only: false,
            };
            EditorAction::None
        } else {
            self.cleanup_all_clean_swaps();
            EditorAction::Quit(0)
        }
    }

    fn request_close_tab(&mut self) -> EditorAction {
        if self.tab().buffer.is_modified() {
            self.mode = Mode::ConfirmQuit {
                close_tab_only: true,
            };
            return EditorAction::None;
        }
        self.close_active_tab_discard()
    }

    fn close_active_tab_discard(&mut self) -> EditorAction {
        if let Some(ref p) = self.tabs[self.active].path {
            storage::remove_swap(p);
        }
        if self.tabs.len() <= 1 {
            return EditorAction::Quit(0);
        }
        self.tabs.remove(self.active);
        if self.active >= self.tabs.len() {
            self.active = self.tabs.len() - 1;
        }
        self.check_active_tab_notices();
        EditorAction::None
    }

    fn cleanup_all_clean_swaps(&self) {
        for tab in &self.tabs {
            if let Some(ref p) = tab.path {
                storage::remove_swap(p);
            }
        }
    }

    fn try_save(&mut self, after: AfterSave) -> EditorAction {
        let Some(target) = self.tab().path.clone() else {
            self.mode = Mode::SaveAs {
                input: String::new(),
                after,
            };
            return EditorAction::None;
        };
        if storage::changed_on_disk(&target, self.tab().stamp) {
            self.mode = Mode::ConfirmOverwrite {
                target_path: target,
                after,
            };
            return EditorAction::None;
        }
        self.perform_save(&target, after)
    }

    fn complete_after_save(&mut self, after: AfterSave) -> EditorAction {
        match after {
            AfterSave::Stay => EditorAction::None,
            AfterSave::CloseTab => self.close_active_tab_discard(),
            AfterSave::Quit => {
                if let Some(idx) = self.tabs.iter().position(|t| t.buffer.is_modified()) {
                    self.active = idx;
                    self.mode = Mode::ConfirmQuit {
                        close_tab_only: false,
                    };
                    EditorAction::None
                } else {
                    self.cleanup_all_clean_swaps();
                    EditorAction::Quit(0)
                }
            }
        }
    }

    fn perform_save(&mut self, target: &str, after: AfterSave) -> EditorAction {
        match storage::save_atomic(target, &self.tab().buffer) {
            Ok(stamp) => {
                let first = self.tab().buffer.line_text(0);
                let lang = Language::detect(Some(target), Some(&first));
                let tab = self.tab_mut();
                tab.path = Some(String::from(target));
                tab.title = path::file_name(target)
                    .map(String::from)
                    .unwrap_or_else(|| String::from(target));
                tab.language = lang;
                tab.invalidate_syntax_from(0);
                tab.buffer.mark_saved();
                tab.stamp = Some(stamp);
                tab.last_swap_rev = tab.buffer.revision();
                tab.edits_since_swap = 0;
                storage::remove_swap(target);
                let bytes = tab.buffer.len_bytes();
                self.set_status(format!("Saved {target} ({bytes} bytes)"), false);
                self.complete_after_save(after)
            }
            Err(Errno::EACCES | Errno::EPERM) => {
                self.mode = Mode::ConfirmSudo {
                    target_path: String::from(target),
                    after,
                };
                EditorAction::None
            }
            Err(e) => {
                self.set_status(format!("Save failed: {e}"), true);
                EditorAction::None
            }
        }
    }

    fn update_live_find(&mut self) {
        let (query_str, origin) = match &self.mode {
            Mode::Find { query, origin, .. } => (query.clone(), *origin),
            _ => return,
        };
        self.last_search = query_str.clone();
        match CompiledQuery::compile(&query_str, self.search_options) {
            Ok(compiled) => {
                if let Mode::Find { error, .. } = &mut self.mode {
                    *error = None;
                }
                if !compiled.is_empty()
                    && let Some(m) = compiled.find_next(&self.tab().buffer, origin, true)
                {
                    let tab = self.tab_mut();
                    tab.anchor = Some(m.start);
                    tab.cursor = m.end;
                }
            }
            Err(msg) => {
                if let Mode::Find { error, .. } = &mut self.mode {
                    *error = Some(msg);
                }
            }
        }
    }

    fn update_replace_find(&mut self) {
        let query_str = match &self.mode {
            Mode::ReplaceFind { query, .. } => query.clone(),
            _ => return,
        };
        self.last_search = query_str.clone();
        match CompiledQuery::compile(&query_str, self.search_options) {
            Ok(compiled) => {
                if let Mode::ReplaceFind { error, .. } = &mut self.mode {
                    *error = None;
                }
                if !compiled.is_empty()
                    && let Some(m) = compiled.find_next(&self.tab().buffer, self.tab().cursor, true)
                {
                    let tab = self.tab_mut();
                    tab.anchor = Some(m.start);
                    tab.cursor = m.end;
                }
            }
            Err(msg) => {
                if let Mode::ReplaceFind { error, .. } = &mut self.mode {
                    *error = Some(msg);
                }
            }
        }
    }

    fn repeat_search(&mut self, forward: bool) {
        if self.last_search.is_empty() {
            return;
        }
        let Ok(compiled) = CompiledQuery::compile(&self.last_search, self.search_options) else {
            return;
        };
        let found = if forward {
            let tab = self.tab();
            let zero_width_selected = tab.anchor == Some(tab.cursor);
            let mut start = tab.cursor;
            if zero_width_selected {
                start = if start < tab.buffer.len_bytes() {
                    tab.buffer.rope().next_char_boundary(start)
                } else {
                    0
                };
            }
            let mut m = compiled.find_next(&tab.buffer, start, true);
            if let Some(hit) = m
                && hit.start == hit.end
                && hit.start == tab.cursor
                && !zero_width_selected
            {
                let next_start = if hit.end < tab.buffer.len_bytes() {
                    tab.buffer.rope().next_char_boundary(hit.end)
                } else {
                    0
                };
                m = compiled.find_next(&tab.buffer, next_start, true);
            }
            m
        } else {
            let before = self
                .tab()
                .selection_range()
                .map_or(self.tab().cursor, |(s, _)| s);
            compiled.find_prev(&self.tab().buffer, before, true)
        };
        if let Some(m) = found {
            let tab = self.tab_mut();
            tab.anchor = Some(m.start);
            tab.cursor = m.end;
        } else {
            self.set_status("No match found", true);
        }
    }

    fn handle_find_key(&mut self, key: KeyEvent) -> EditorAction {
        match (key.code, key.mods.ctrl, key.mods.alt, key.mods.shift) {
            (KeyCode::Escape, _, _, _) => {
                self.mode = Mode::Normal;
            }
            (KeyCode::Enter | KeyCode::Down | KeyCode::F(3), false, false, false) => {
                self.repeat_search(true);
            }
            (KeyCode::Up, false, false, false)
            | (KeyCode::Enter | KeyCode::F(3), false, false, true) => {
                self.repeat_search(false);
            }
            (KeyCode::Char('r') | KeyCode::Char('R'), false, true, _) => {
                self.search_options.regex = !self.search_options.regex;
                self.update_live_find();
            }
            (KeyCode::Char('c') | KeyCode::Char('C'), false, true, _) => {
                self.search_options.case_sensitive = !self.search_options.case_sensitive;
                self.update_live_find();
            }
            (KeyCode::Char('u') | KeyCode::Char('U'), true, false, _) => {
                if let Mode::Find { query, .. } = &mut self.mode {
                    query.clear();
                }
                self.update_live_find();
            }
            (KeyCode::Backspace, _, _, _) => {
                if let Mode::Find { query, .. } = &mut self.mode {
                    query.pop();
                }
                self.update_live_find();
            }
            (KeyCode::Char(ch), false, false, _) => {
                if let Mode::Find { query, .. } = &mut self.mode {
                    query.push(ch);
                }
                self.update_live_find();
            }
            _ => {}
        }
        EditorAction::None
    }

    fn handle_replace_find_key(&mut self, key: KeyEvent) -> EditorAction {
        match (key.code, key.mods.ctrl, key.mods.alt) {
            (KeyCode::Escape, _, _) => self.mode = Mode::Normal,
            (KeyCode::Char('r') | KeyCode::Char('R'), false, true) => {
                self.search_options.regex = !self.search_options.regex;
                self.update_replace_find();
            }
            (KeyCode::Char('c') | KeyCode::Char('C'), false, true) => {
                self.search_options.case_sensitive = !self.search_options.case_sensitive;
                self.update_replace_find();
            }
            (KeyCode::Enter, false, false) => {
                if let Mode::ReplaceFind { query, error } = &self.mode {
                    if error.is_some() || query.is_empty() {
                        return EditorAction::None;
                    }
                    let q = query.clone();
                    let current = CompiledQuery::compile(&q, self.search_options)
                        .ok()
                        .and_then(|c| {
                            let from = self
                                .tab()
                                .selection_range()
                                .map_or(self.tab().cursor, |(s, _)| s);
                            c.find_next(&self.tab().buffer, from, true)
                        });
                    if let Some(m) = current {
                        let tab = self.tab_mut();
                        tab.anchor = Some(m.start);
                        tab.cursor = m.end;
                    }
                    self.mode = Mode::ReplaceWith {
                        query: q,
                        replacement: String::new(),
                        current,
                    };
                }
            }
            (KeyCode::Char('u') | KeyCode::Char('U'), true, false) => {
                if let Mode::ReplaceFind { query, .. } = &mut self.mode {
                    query.clear();
                }
                self.update_replace_find();
            }
            (KeyCode::Backspace, _, _) => {
                if let Mode::ReplaceFind { query, .. } = &mut self.mode {
                    query.pop();
                }
                self.update_replace_find();
            }
            (KeyCode::Char(ch), false, false) => {
                if let Mode::ReplaceFind { query, .. } = &mut self.mode {
                    query.push(ch);
                }
                self.update_replace_find();
            }
            _ => {}
        }
        EditorAction::None
    }

    fn handle_replace_with_key(&mut self, key: KeyEvent) -> EditorAction {
        match (key.code, key.mods.ctrl, key.mods.alt) {
            (KeyCode::Escape, _, _) => self.mode = Mode::Normal,
            (KeyCode::Enter, false, false) => {
                if let Mode::ReplaceWith {
                    query,
                    replacement,
                    current,
                } = self.mode.clone()
                {
                    if current.is_none() {
                        self.mode = Mode::Normal;
                        self.set_status("No match found", true);
                    } else {
                        self.mode = Mode::ReplaceConfirm {
                            query,
                            replacement,
                            current,
                            replaced: 0,
                        };
                    }
                }
            }
            (KeyCode::Backspace, _, _) => {
                if let Mode::ReplaceWith { replacement, .. } = &mut self.mode {
                    replacement.pop();
                }
            }
            (KeyCode::Char(ch), false, false) => {
                if let Mode::ReplaceWith { replacement, .. } = &mut self.mode {
                    replacement.push(ch);
                }
            }
            _ => {}
        }
        EditorAction::None
    }

    fn handle_replace_confirm_key(&mut self, key: KeyEvent, now_ms: u64) -> EditorAction {
        let Mode::ReplaceConfirm {
            query,
            replacement,
            current,
            replaced,
        } = self.mode.clone()
        else {
            return EditorAction::None;
        };
        let Ok(compiled) = CompiledQuery::compile(&query, self.search_options) else {
            self.mode = Mode::Normal;
            return EditorAction::None;
        };
        match key.code {
            KeyCode::Escape | KeyCode::Char('q') => {
                self.mode = Mode::Normal;
                if replaced > 0 {
                    self.set_status(format!("Replaced {replaced} occurrences"), false);
                }
            }
            KeyCode::Char('y') | KeyCode::Enter => {
                if !self.guard_writable() {
                    self.mode = Mode::Normal;
                    return EditorAction::None;
                }
                if let Some(m) = current {
                    let expanded =
                        compiled.preview_replacement(&self.tab().buffer, m, &replacement);
                    let tab = self.tab_mut();
                    let edit_line = tab.buffer.byte_to_line(m.start);
                    let end = tab.buffer.replace_range(
                        m.start,
                        m.end,
                        &expanded,
                        EditKind::Atomic,
                        tab.cursor,
                        tab.anchor,
                        m.start + expanded.len(),
                        None,
                        now_ms,
                    );
                    tab.cursor = end;
                    tab.anchor = None;
                    tab.invalidate_syntax_from(edit_line);
                    tab.edits_since_swap += 1;
                    self.last_edit_ms = now_ms;

                    let next = if m.start == m.end && end == m.start {
                        if end < self.tab().buffer.len_bytes() {
                            let step = self.tab().buffer.rope().next_char_boundary(end);
                            compiled.find_next(&self.tab().buffer, step, false)
                        } else {
                            None
                        }
                    } else {
                        compiled.find_next(&self.tab().buffer, end, false)
                    };
                    if let Some(nm) = next {
                        let tab = self.tab_mut();
                        tab.anchor = Some(nm.start);
                        tab.cursor = nm.end;
                        self.mode = Mode::ReplaceConfirm {
                            query,
                            replacement,
                            current: Some(nm),
                            replaced: replaced + 1,
                        };
                    } else {
                        self.mode = Mode::Normal;
                        self.set_status(format!("Replaced {} occurrences", replaced + 1), false);
                    }
                } else {
                    self.mode = Mode::Normal;
                }
            }
            KeyCode::Char('n') | KeyCode::Right => {
                let from = match current {
                    Some(m) if m.start == m.end => {
                        if m.end < self.tab().buffer.len_bytes() {
                            self.tab().buffer.rope().next_char_boundary(m.end)
                        } else {
                            0
                        }
                    }
                    Some(m) => m.end,
                    None => self.tab().cursor,
                };
                let next = compiled.find_next(&self.tab().buffer, from, true);
                if let Some(nm) = next {
                    let tab = self.tab_mut();
                    tab.anchor = Some(nm.start);
                    tab.cursor = nm.end;
                    self.mode = Mode::ReplaceConfirm {
                        query,
                        replacement,
                        current: Some(nm),
                        replaced,
                    };
                } else {
                    self.mode = Mode::Normal;
                }
            }
            KeyCode::Char('a') => {
                if !self.guard_writable() {
                    self.mode = Mode::Normal;
                    return EditorAction::None;
                }
                let (matches, truncated) = compiled.find_all_with_truncated(&self.tab().buffer);
                if matches.is_empty() {
                    self.mode = Mode::Normal;
                    self.set_status("No match found", true);
                    return EditorAction::None;
                }
                let expanded_list: Vec<String> = matches
                    .iter()
                    .map(|&m| compiled.preview_replacement(&self.tab().buffer, m, &replacement))
                    .collect();
                let count = matches.len();
                let tab = self.tab_mut();
                let before_cursor = tab.cursor;
                let before_anchor = tab.anchor;
                tab.buffer.begin_group(before_cursor, before_anchor, now_ms);
                let mut final_cursor = before_cursor;
                for (&m, repl) in matches.iter().zip(expanded_list.iter()).rev() {
                    final_cursor = tab.buffer.replace_range(
                        m.start,
                        m.end,
                        repl,
                        EditKind::Atomic,
                        final_cursor,
                        None,
                        m.start + repl.len(),
                        None,
                        now_ms,
                    );
                }
                tab.cursor = final_cursor.min(tab.buffer.len_bytes());
                tab.anchor = None;
                tab.buffer.end_group(tab.cursor, None);
                tab.invalidate_syntax_from(0);
                tab.edits_since_swap += 1;
                self.last_edit_ms = now_ms;
                self.mode = Mode::Normal;
                if truncated {
                    self.set_status(
                        format!(
                            "Replaced {count} occurrences (capped at {}; run again for more)",
                            crate::search::MAX_MATCHES
                        ),
                        true,
                    );
                } else {
                    self.set_status(format!("Replaced {count} occurrences"), false);
                }
            }
            _ => {}
        }
        EditorAction::None
    }

    fn handle_goto_key(&mut self, key: KeyEvent) -> EditorAction {
        match key.code {
            KeyCode::Escape => self.mode = Mode::Normal,
            KeyCode::Enter => {
                if let Mode::GoToLine { input } = self.mode.clone() {
                    self.mode = Mode::Normal;
                    let trimmed = input.trim();
                    if !trimmed.is_empty() {
                        let (l_str, c_str) = match trimmed.split_once(':') {
                            Some((l, c)) => (l, Some(c)),
                            None => (trimmed, None),
                        };
                        if let Ok(line1) = l_str.parse::<usize>() {
                            let col1 = c_str.and_then(|c| c.parse::<usize>().ok()).unwrap_or(1);
                            self.tab_mut().goto_line_col(line1.max(1), col1.max(1));
                        } else {
                            self.set_status("Invalid line number", true);
                        }
                    }
                }
            }
            KeyCode::Backspace => {
                if let Mode::GoToLine { input } = &mut self.mode {
                    input.pop();
                }
            }
            KeyCode::Char(ch) if ch.is_ascii_digit() || ch == ':' => {
                if let Mode::GoToLine { input } = &mut self.mode {
                    input.push(ch);
                }
            }
            _ => {}
        }
        EditorAction::None
    }

    fn handle_save_as_key(&mut self, key: KeyEvent) -> EditorAction {
        match key.code {
            KeyCode::Escape => self.mode = Mode::Normal,
            KeyCode::Enter => {
                if let Mode::SaveAs { input, after } = self.mode.clone() {
                    self.mode = Mode::Normal;
                    let target = input.trim();
                    if !target.is_empty() {
                        return self.perform_save(target, after);
                    }
                }
            }
            KeyCode::Backspace => {
                if let Mode::SaveAs { input, .. } = &mut self.mode {
                    input.pop();
                }
            }
            KeyCode::Char(ch) if !key.mods.ctrl && !key.mods.alt => {
                if let Mode::SaveAs { input, .. } = &mut self.mode {
                    input.push(ch);
                }
            }
            _ => {}
        }
        EditorAction::None
    }

    fn handle_open_file_key(&mut self, key: KeyEvent) -> EditorAction {
        match key.code {
            KeyCode::Escape => self.mode = Mode::Normal,
            KeyCode::Enter => {
                if let Mode::OpenFile { input } = self.mode.clone() {
                    self.mode = Mode::Normal;
                    let trimmed = input.trim();
                    if !trimmed.is_empty() {
                        let (path_str, line, col) = parse_file_location(trimmed);
                        match Tab::open_file(&path_str, line, col) {
                            Ok(tab) => {
                                self.tabs.push(tab);
                                self.active = self.tabs.len() - 1;
                                self.check_active_tab_notices();
                            }
                            Err(e) => self.set_status(format!("Cannot open {path_str}: {e}"), true),
                        }
                    }
                }
            }
            KeyCode::Backspace => {
                if let Mode::OpenFile { input } = &mut self.mode {
                    input.pop();
                }
            }
            KeyCode::Char(ch) if !key.mods.ctrl && !key.mods.alt => {
                if let Mode::OpenFile { input } = &mut self.mode {
                    input.push(ch);
                }
            }
            _ => {}
        }
        EditorAction::None
    }

    fn handle_confirm_quit_key(&mut self, key: KeyEvent, close_tab_only: bool) -> EditorAction {
        match key.code {
            KeyCode::Char('y') | KeyCode::Char('Y') => {
                self.mode = Mode::Normal;
                let after = if close_tab_only {
                    AfterSave::CloseTab
                } else {
                    if !self.tab().buffer.is_modified()
                        && let Some(idx) = self.tabs.iter().position(|t| t.buffer.is_modified())
                    {
                        self.active = idx;
                    }
                    AfterSave::Quit
                };
                self.try_save(after)
            }
            KeyCode::Char('n') | KeyCode::Char('N') => {
                self.mode = Mode::Normal;
                if close_tab_only {
                    self.close_active_tab_discard()
                } else {
                    self.cleanup_all_clean_swaps();
                    EditorAction::Quit(0)
                }
            }
            KeyCode::Char('c') | KeyCode::Char('C') | KeyCode::Escape => {
                self.mode = Mode::Normal;
                EditorAction::None
            }
            _ => EditorAction::None,
        }
    }

    fn handle_confirm_overwrite_key(
        &mut self,
        key: KeyEvent,
        target: &str,
        after: AfterSave,
    ) -> EditorAction {
        match key.code {
            KeyCode::Char('y') | KeyCode::Char('Y') => {
                self.mode = Mode::Normal;
                self.perform_save(target, after)
            }
            KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Escape => {
                self.mode = Mode::Normal;
                self.set_status("Save cancelled", false);
                EditorAction::None
            }
            _ => EditorAction::None,
        }
    }

    fn handle_confirm_sudo_key(
        &mut self,
        key: KeyEvent,
        target: &str,
        after: AfterSave,
    ) -> EditorAction {
        match key.code {
            KeyCode::Char('y') | KeyCode::Char('Y') => {
                self.mode = Mode::Normal;
                EditorAction::SudoSave {
                    tab_index: self.active,
                    target_path: String::from(target),
                    after,
                }
            }
            KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Escape => {
                self.mode = Mode::Normal;
                self.set_status("Save cancelled", false);
                EditorAction::None
            }
            _ => EditorAction::None,
        }
    }

    fn handle_confirm_recovery_key(&mut self, key: KeyEvent, swap_path: &str) {
        match key.code {
            KeyCode::Char('r') | KeyCode::Char('R') => {
                self.mode = Mode::Normal;
                let res = match self.tab().path.as_deref() {
                    Some(p) => storage::read_swap_for(swap_path, p),
                    None => storage::read_swap(swap_path),
                };
                match res {
                    Ok(buf) => {
                        let tab = self.tab_mut();
                        tab.buffer = buf;
                        tab.cursor = 0;
                        tab.anchor = None;
                        tab.invalidate_syntax_from(0);
                        self.set_status("Recovered unsaved changes from swap file", false);
                    }
                    Err(e) => self.set_status(format!("Recovery failed: {e}"), true),
                }
            }
            KeyCode::Char('d') | KeyCode::Char('D') => {
                self.mode = Mode::Normal;
                if let Some(p) = self.tab().path.clone() {
                    storage::remove_swap(&p);
                }
                self.set_status("Deleted recovery file", false);
            }
            KeyCode::Char('i') | KeyCode::Char('I') | KeyCode::Escape => {
                self.mode = Mode::Normal;
                self.set_status("Ignored recovery file", false);
            }
            _ => {}
        }
    }

    fn handle_help_key(&mut self, key: KeyEvent) {
        let Mode::Help { scroll } = &mut self.mode else {
            return;
        };
        match key.code {
            KeyCode::Escape | KeyCode::F(1) | KeyCode::Char('q') => self.mode = Mode::Normal,
            KeyCode::Up => *scroll = scroll.saturating_sub(1),
            KeyCode::Down => *scroll = (*scroll + 1).min(HELP_LINES.len().saturating_sub(1)),
            KeyCode::PageUp => *scroll = scroll.saturating_sub(5),
            KeyCode::PageDown => *scroll = (*scroll + 5).min(HELP_LINES.len().saturating_sub(1)),
            _ => {}
        }
    }

    fn filtered_palette(&self, query: &str) -> Vec<&'static PaletteCommand> {
        if query.is_empty() {
            return PALETTE_COMMANDS.iter().collect();
        }
        let mut scored: Vec<(i32, &'static PaletteCommand)> = PALETTE_COMMANDS
            .iter()
            .filter_map(|cmd| fuzzy_match(query, cmd.label).map(|m| (m.score, cmd)))
            .collect();
        scored.sort_by_key(|a| core::cmp::Reverse(a.0));
        scored.into_iter().map(|(_, c)| c).collect()
    }

    fn handle_palette_key(&mut self, key: KeyEvent, now_ms: u64) -> EditorAction {
        let Mode::Palette { query, selected } = self.mode.clone() else {
            return EditorAction::None;
        };
        let items = self.filtered_palette(&query);
        match key.code {
            KeyCode::Escape => self.mode = Mode::Normal,
            KeyCode::Up => {
                let next = selected.saturating_sub(1);
                self.mode = Mode::Palette {
                    query,
                    selected: next,
                };
            }
            KeyCode::Down => {
                let next = if items.is_empty() {
                    0
                } else {
                    (selected + 1).min(items.len() - 1)
                };
                self.mode = Mode::Palette {
                    query,
                    selected: next,
                };
            }
            KeyCode::Enter => {
                self.mode = Mode::Normal;
                if let Some(cmd) = items.get(selected) {
                    return self.execute_palette_command(cmd.id, now_ms);
                }
            }
            KeyCode::Backspace => {
                let mut q = query;
                q.pop();
                self.mode = Mode::Palette {
                    query: q,
                    selected: 0,
                };
            }
            KeyCode::Char(ch) if !key.mods.ctrl && !key.mods.alt => {
                let mut q = query;
                q.push(ch);
                self.mode = Mode::Palette {
                    query: q,
                    selected: 0,
                };
            }
            _ => {}
        }
        EditorAction::None
    }

    fn show_tab_bar(&self) -> bool {
        self.tabs.len() > 1 || self.rows >= 8
    }

    fn viewport_rows(&self) -> usize {
        let top = usize::from(self.show_tab_bar());
        let bottom = 2; // Status bar + bottom hint/prompt bar.
        self.rows.saturating_sub(top + bottom).max(1)
    }

    fn compute_gutter_width(&self) -> usize {
        if !self.show_line_numbers || self.cols < 22 {
            return 0;
        }
        let lines = self.tab().buffer.line_count();
        let digits = digit_count(lines).max(2);
        // Compact gutter on narrow terminals.
        if digits + 2 + 10 > self.cols {
            return 0;
        }
        digits + 2
    }

    /// Render the current state into the differential screen buffer and return
    /// the ANSI output string to flush to the terminal.
    pub fn render(&mut self) -> String {
        let rows = self.rows;
        let cols = self.cols;
        let show_tabs = self.show_tab_bar();
        let text_top = usize::from(show_tabs);
        let text_rows = self.viewport_rows();
        let gutter = self.compute_gutter_width();
        let text_cols = cols.saturating_sub(gutter).max(1);

        self.text_top_row = text_top;
        self.gutter_width = gutter;
        if self.follow_cursor {
            self.ensure_cursor_visible(text_rows, text_cols);
        }

        // Compute active search matches for visible lines.
        let active_search_pattern = match &self.mode {
            Mode::Find { query, .. }
            | Mode::ReplaceFind { query, .. }
            | Mode::ReplaceWith { query, .. }
            | Mode::ReplaceConfirm { query, .. } => query.clone(),
            _ => self.last_search.clone(),
        };
        let compiled_search = if active_search_pattern.is_empty() {
            None
        } else {
            CompiledQuery::compile(&active_search_pattern, self.search_options).ok()
        };
        let current_replace_match = match &self.mode {
            Mode::ReplaceWith { current, .. } | Mode::ReplaceConfirm { current, .. } => *current,
            _ => None,
        };

        let bracket_pair = find_matching_bracket(&self.tab().buffer, self.tab().cursor);

        // Prepare visible rows and syntax highlights.
        let scroll_line = self.tab().scroll_line;
        let scroll_subrow = self.tab().scroll_subrow;
        let scroll_x = if self.soft_wrap {
            0
        } else {
            self.tab().scroll_x
        };
        let line_count = self.tab().buffer.line_count();
        let selection = self.tab().selection_range();
        let cursor = self.tab().cursor;
        let cursor_line = self.tab().buffer.byte_to_line(cursor);
        let lang = self.tab().language;

        let mut syntax_state = self.tab_mut().syntax_state_for(scroll_line);
        let visible_matches = compiled_search
            .as_ref()
            .map(|q| {
                q.find_in_lines(
                    &self.tab().buffer,
                    scroll_line,
                    (scroll_line + text_rows + 2).min(line_count),
                    2048,
                )
            })
            .unwrap_or_default();

        // Take grid temporarily or draw directly into self.renderer.next.
        let mut grid = Grid::new(rows, cols);
        grid.clear(CellStyle::surface());

        self.tab_hits.clear();
        if show_tabs {
            self.draw_tab_bar(&mut grid);
        }

        self.rendered_rows.clear();
        let mut screen_row = 0usize;
        let mut buf_line = scroll_line;
        let mut tokens = Vec::new();
        let mut editor_cursor_screen: Option<(usize, usize)> = None;

        while screen_row < text_rows && buf_line < line_count {
            let (lstart, lend) = self.tab().buffer.line_range(buf_line);
            let line_text = self.tab().buffer.slice(lstart, lend);
            syntax_state = tokenize_line(lang, &line_text, syntax_state, &mut tokens);

            let segments = if self.soft_wrap {
                wrap_line_segments(&line_text, text_cols)
            } else {
                vec![(0usize, line_text.len())]
            };

            let start_seg = if buf_line == scroll_line {
                scroll_subrow.min(segments.len().saturating_sub(1))
            } else {
                0
            };

            for (seg_idx, &(seg_start, seg_end)) in segments.iter().enumerate().skip(start_seg) {
                if screen_row >= text_rows {
                    break;
                }
                let y = text_top + screen_row;
                // Gutter.
                if gutter > 0 {
                    let gstyle = if buf_line == cursor_line {
                        CellStyle::gutter_active()
                    } else {
                        CellStyle::gutter()
                    };
                    for c in 0..gutter {
                        grid.put_char(y, c, ' ', gstyle);
                    }
                    if seg_idx == 0 {
                        let num = format!("{:>width$} ", buf_line + 1, width = gutter - 2);
                        grid.put_str(y, 0, gutter - 1, &num, gstyle);
                    }
                }

                self.rendered_rows.push(RenderedRow {
                    line_idx: buf_line,
                    byte_start: seg_start,
                    byte_end: seg_end,
                    scroll_x,
                });

                // Draw characters of this segment with syntax + overlays.
                let mut vcol = 0usize;
                let mut tok_idx = 0usize;
                while tok_idx < tokens.len() && tokens[tok_idx].end <= seg_start {
                    tok_idx += 1;
                }

                let seg_str = &line_text[seg_start..seg_end];
                for (rel_b, ch) in seg_str.char_indices() {
                    let line_b = seg_start + rel_b;
                    let abs_b = lstart + line_b;

                    while tok_idx < tokens.len() && tokens[tok_idx].end <= line_b {
                        tok_idx += 1;
                    }
                    let tok_kind = tokens
                        .get(tok_idx)
                        .filter(|t| line_b >= t.start && line_b < t.end)
                        .map_or(TokenKind::Normal, |t| t.kind);

                    let style = resolve_cell_style(
                        abs_b,
                        tok_kind,
                        selection,
                        &visible_matches,
                        current_replace_match,
                        bracket_pair,
                    );

                    if abs_b == cursor && vcol >= scroll_x && vcol < scroll_x + text_cols {
                        editor_cursor_screen = Some((y, gutter + (vcol - scroll_x)));
                    }

                    let w = char_display_width(ch, vcol);
                    if ch == '\t' {
                        for step in 0..w {
                            let c_pos = vcol + step;
                            if c_pos >= scroll_x && c_pos < scroll_x + text_cols {
                                grid.put_char(y, gutter + (c_pos - scroll_x), ' ', style);
                            }
                        }
                    } else if vcol >= scroll_x && vcol + w <= scroll_x + text_cols {
                        if ch.is_control() {
                            grid.put_char(y, gutter + (vcol - scroll_x), '?', style);
                        } else {
                            grid.put_char(y, gutter + (vcol - scroll_x), ch, style);
                        }
                    }
                    vcol += w;
                }

                // Cursor at end of line / segment.
                if cursor == lstart + seg_end && seg_idx + 1 == segments.len() {
                    if vcol >= scroll_x && vcol <= scroll_x + text_cols {
                        let cx = (gutter + (vcol - scroll_x)).min(cols - 1);
                        editor_cursor_screen = Some((y, cx));
                    }
                } else if cursor == lstart + seg_end
                    && seg_idx + 1 < segments.len()
                    && editor_cursor_screen.is_none()
                {
                    let cx = (gutter + vcol.saturating_sub(scroll_x)).min(cols - 1);
                    editor_cursor_screen = Some((y, cx));
                }

                screen_row += 1;
            }
            buf_line += 1;
        }

        // Fill empty rows below end of file with subtle tilde marker.
        while screen_row < text_rows {
            let y = text_top + screen_row;
            grid.put_char(y, 0, '~', CellStyle::gutter());
            screen_row += 1;
        }

        // Draw status bar and prompt/hint bar.
        let status_row = rows - 2;
        let bottom_row = rows - 1;
        self.draw_status_bar(
            &mut grid,
            status_row,
            &compiled_search,
            current_replace_match,
        );
        let prompt_cursor = self.draw_bottom_bar(&mut grid, bottom_row);

        // Draw modal overlays (Help / Command Palette) over the text area.
        let overlay_cursor = match &self.mode {
            Mode::Help { scroll } => {
                self.draw_help_overlay(&mut grid, *scroll);
                None
            }
            Mode::Palette { query, selected } => {
                self.draw_palette_overlay(&mut grid, query, *selected)
            }
            _ => None,
        };

        let final_cursor = overlay_cursor.or(prompt_cursor).or(editor_cursor_screen);

        self.renderer.next = grid;
        self.dirty = false;
        self.renderer.diff(final_cursor)
    }

    fn ensure_cursor_visible(&mut self, text_rows: usize, text_cols: usize) {
        let soft_wrap = self.soft_wrap;
        let tab = self.tab_mut();
        let cur_line = tab.buffer.byte_to_line(tab.cursor);
        let (ls, le) = tab.buffer.line_range(cur_line);
        let line = tab.buffer.slice(ls, le);
        let rel = tab.cursor.saturating_sub(ls).min(line.len());

        if !soft_wrap {
            if cur_line < tab.scroll_line {
                tab.scroll_line = cur_line;
            } else if cur_line >= tab.scroll_line + text_rows {
                tab.scroll_line = cur_line + 1 - text_rows;
            }
            tab.scroll_subrow = 0;
            let vcol = visual_width_of(&line[..rel]);
            if vcol < tab.scroll_x {
                tab.scroll_x = vcol;
            } else if vcol >= tab.scroll_x + text_cols {
                tab.scroll_x = vcol + 1 - text_cols;
            }
        } else {
            tab.scroll_x = 0;
            let cur_segs = wrap_line_segments(&line, text_cols);
            let mut cur_subrow = cur_segs.len().saturating_sub(1);
            for (idx, &(s, e)) in cur_segs.iter().enumerate() {
                let is_last = idx + 1 == cur_segs.len();
                if rel >= s && (rel < e || (is_last && rel <= e)) {
                    cur_subrow = idx;
                    break;
                }
            }

            if cur_line < tab.scroll_line
                || (cur_line == tab.scroll_line && cur_subrow < tab.scroll_subrow)
            {
                tab.scroll_line = cur_line;
                tab.scroll_subrow = cur_subrow;
            } else {
                let mut rows_needed = 0usize;
                let mut overflow = false;
                if tab.scroll_line == cur_line {
                    rows_needed = cur_subrow.saturating_sub(tab.scroll_subrow) + 1;
                    if rows_needed > text_rows {
                        overflow = true;
                    }
                } else {
                    for li in tab.scroll_line..=cur_line {
                        let seg_count = if li == cur_line {
                            cur_subrow + 1
                        } else {
                            let ltext = tab.buffer.line_text(li);
                            let total = wrap_line_segments(&ltext, text_cols).len();
                            if li == tab.scroll_line {
                                total.saturating_sub(tab.scroll_subrow)
                            } else {
                                total
                            }
                        };
                        rows_needed = rows_needed.saturating_add(seg_count);
                        if rows_needed > text_rows {
                            overflow = true;
                            break;
                        }
                    }
                }

                if overflow {
                    let mut back = text_rows.saturating_sub(1);
                    let mut s_line = cur_line;
                    let mut s_sub = cur_subrow;
                    while back > 0 {
                        if s_sub > 0 {
                            let step = back.min(s_sub);
                            s_sub -= step;
                            back -= step;
                        } else if s_line > 0 {
                            s_line -= 1;
                            let ltext = tab.buffer.line_text(s_line);
                            let total = wrap_line_segments(&ltext, text_cols).len();
                            s_sub = total.saturating_sub(1);
                            back -= 1;
                        } else {
                            break;
                        }
                    }
                    tab.scroll_line = s_line;
                    tab.scroll_subrow = s_sub;
                }
            }
        }
    }

    fn draw_tab_bar(&mut self, grid: &mut Grid) {
        grid.fill_row(0, CellStyle::tab_inactive());
        let mut col = 0usize;
        for (idx, tab) in self.tabs.iter().enumerate() {
            if col >= self.cols {
                break;
            }
            let star = if tab.buffer.is_modified() { "*" } else { "" };
            let label = format!(" {}:{}{} ", idx + 1, tab.title, star);
            let style = if idx == self.active {
                CellStyle::tab_active()
            } else {
                CellStyle::tab_inactive()
            };
            let start = col;
            col = grid.put_str(0, col, self.cols, &label, style);
            self.tab_hits.push(TabHit {
                tab_idx: idx,
                col_start: start,
                col_end: col,
            });
            if col < self.cols {
                grid.put_char(0, col, ' ', CellStyle::tab_inactive());
                col += 1;
            }
        }
    }

    fn draw_status_bar(
        &self,
        grid: &mut Grid,
        row: usize,
        compiled_search: &Option<CompiledQuery>,
        current_replace: Option<SearchMatch>,
    ) {
        grid.fill_row(row, CellStyle::status_bar());
        let tab = self.tab();
        let line = tab.buffer.byte_to_line(tab.cursor) + 1;
        let (ls, _) = tab.buffer.line_range(line - 1);
        let col = tab.buffer.slice(ls, tab.cursor).chars().count() + 1;

        // Replace preview takes priority on status bar when in ReplaceWith / ReplaceConfirm.
        if let Mode::ReplaceWith { replacement, .. } | Mode::ReplaceConfirm { replacement, .. } =
            &self.mode
            && let (Some(q), Some(m)) = (compiled_search, current_replace)
        {
            let old = tab.buffer.slice(m.start, m.end);
            let new = q.preview_replacement(&tab.buffer, m, replacement);
            let preview = format!(" Preview: '{old}' -> '{new}' ");
            grid.put_str(row, 0, self.cols, &preview, CellStyle::status_accent());
            return;
        }

        if let Some((msg, is_warn)) = &self.status_msg {
            let style = if *is_warn {
                CellStyle::status_warn()
            } else {
                CellStyle::status_accent()
            };
            let padded = format!(" {msg} ");
            grid.put_str(row, 0, self.cols, &padded, style);
            return;
        }

        let mod_mark = if tab.buffer.is_modified() { "*" } else { "" };
        let ro_mark = if tab.read_only { " [RO]" } else { "" };
        let left = format!(" {}{}{} ", tab.title, mod_mark, ro_mark);
        let left_end = grid.put_str(row, 0, self.cols, &left, CellStyle::status_accent());

        let no_eol = if !tab.buffer.is_empty() && !tab.buffer.rope().ends_with_newline() {
            " no-eol"
        } else {
            ""
        };
        let wrap_tag = if self.soft_wrap { " wrap" } else { "" };
        let right = if self.cols >= 48 {
            format!(
                "Ln {line}, Col {col}  {}{no_eol}  {}{wrap_tag} ",
                tab.buffer.line_ending().label(),
                tab.language.name()
            )
        } else {
            format!("{line}:{col} ")
        };
        let right_w = visual_width_of(&right);
        if self.cols > left_end + right_w {
            grid.put_str(
                row,
                self.cols - right_w,
                self.cols,
                &right,
                CellStyle::status_bar(),
            );
        }
    }

    fn draw_bottom_bar(&self, grid: &mut Grid, row: usize) -> Option<(usize, usize)> {
        grid.fill_row(row, CellStyle::prompt_bar());
        let style = CellStyle::prompt_bar();
        let warn = CellStyle::status_warn();
        match &self.mode {
            Mode::Normal | Mode::Help { .. } | Mode::Palette { .. } => {
                let hints = if self.cols >= 64 {
                    " ^S Save  ^Q Quit  ^F Find  ^R Replace  ^G GoTo  ^P Cmd  F1 Help"
                } else if self.cols >= 36 {
                    " ^S Save ^Q Quit ^F Find ^P Cmd F1"
                } else {
                    " ^S ^Q ^F ^P F1"
                };
                grid.put_str(row, 0, self.cols, hints, style);
                None
            }
            Mode::Find { query, error, .. } => {
                let flags = format!(
                    "[{}{}]",
                    if self.search_options.regex { "R" } else { "L" },
                    if self.search_options.case_sensitive {
                        "C"
                    } else {
                        "i"
                    }
                );
                let prefix = format!("Find {flags}: ");
                let mut col = grid.put_str(row, 0, self.cols, &prefix, style);
                col = grid.put_str(row, col, self.cols, query, style);
                if let Some(err) = error {
                    let msg = format!("  ({err})");
                    grid.put_str(row, col, self.cols, &msg, warn);
                }
                Some((row, col.min(self.cols - 1)))
            }
            Mode::ReplaceFind { query, error } => {
                let flags = format!(
                    "[{}{}]",
                    if self.search_options.regex { "R" } else { "L" },
                    if self.search_options.case_sensitive {
                        "C"
                    } else {
                        "i"
                    }
                );
                let prefix = format!("Replace find {flags}: ");
                let mut col = grid.put_str(row, 0, self.cols, &prefix, style);
                col = grid.put_str(row, col, self.cols, query, style);
                if let Some(err) = error {
                    grid.put_str(row, col, self.cols, &format!(" ({err})"), warn);
                }
                Some((row, col.min(self.cols - 1)))
            }
            Mode::ReplaceWith { replacement, .. } => {
                let mut col = grid.put_str(row, 0, self.cols, "Replace with: ", style);
                col = grid.put_str(row, col, self.cols, replacement, style);
                Some((row, col.min(self.cols - 1)))
            }
            Mode::ReplaceConfirm { replaced, .. } => {
                let text = format!("Replace? y=yes n=next a=all Esc=stop ({replaced} done)");
                grid.put_str(row, 0, self.cols, &text, CellStyle::status_accent());
                None
            }
            Mode::GoToLine { input } => {
                let mut col = grid.put_str(row, 0, self.cols, "Go to line[:col]: ", style);
                col = grid.put_str(row, col, self.cols, input, style);
                Some((row, col.min(self.cols - 1)))
            }
            Mode::SaveAs { input, .. } => {
                let mut col = grid.put_str(row, 0, self.cols, "Save as: ", style);
                col = grid.put_str(row, col, self.cols, input, style);
                Some((row, col.min(self.cols - 1)))
            }
            Mode::OpenFile { input } => {
                let mut col = grid.put_str(row, 0, self.cols, "Open file: ", style);
                col = grid.put_str(row, col, self.cols, input, style);
                Some((row, col.min(self.cols - 1)))
            }
            Mode::ConfirmQuit { close_tab_only } => {
                let prompt = if *close_tab_only {
                    "Unsaved tab. Save (y), discard (n), cancel (c)?"
                } else {
                    "Unsaved changes. Save (y), discard (n), cancel (c)?"
                };
                grid.put_str(row, 0, self.cols, prompt, warn);
                None
            }
            Mode::ConfirmOverwrite { .. } => {
                grid.put_str(
                    row,
                    0,
                    self.cols,
                    "File changed on disk. Overwrite? (y/n)",
                    warn,
                );
                None
            }
            Mode::ConfirmSudo { .. } => {
                grid.put_str(
                    row,
                    0,
                    self.cols,
                    "Permission denied. Save with sudo? (y/n)",
                    warn,
                );
                None
            }
            Mode::ConfirmRecovery { .. } => {
                grid.put_str(
                    row,
                    0,
                    self.cols,
                    "Recovery file found. Recover (r), delete (d), ignore (i)?",
                    warn,
                );
                None
            }
        }
    }

    fn draw_help_overlay(&self, grid: &mut Grid, scroll: usize) {
        let top = self.text_top_row;
        let height = self.viewport_rows();
        let width = self.cols.min(62);
        let left = self.cols.saturating_sub(width) / 2;
        let bg = CellStyle::overlay();
        let hdr = CellStyle::status_accent();

        for r in 0..height {
            let y = top + r;
            for c in left..left + width {
                grid.put_char(y, c, ' ', bg);
            }
        }
        grid.put_str(
            top,
            left,
            left + width,
            " Keybindings (Up/Down scroll, Esc/F1 close) ",
            hdr,
        );
        for r in 1..height {
            let idx = scroll + r - 1;
            let Some(&(keys, desc)) = HELP_LINES.get(idx) else {
                break;
            };
            let line = if width >= 40 {
                format!(" {keys:<18} {desc}")
            } else {
                format!(" {keys} {desc}")
            };
            grid.put_str(top + r, left, left + width, &line, bg);
        }
    }

    fn draw_palette_overlay(
        &self,
        grid: &mut Grid,
        query: &str,
        selected: usize,
    ) -> Option<(usize, usize)> {
        let top = self.text_top_row;
        let height = self.viewport_rows();
        let width = self.cols.min(54);
        let left = self.cols.saturating_sub(width) / 2;
        let bg = CellStyle::overlay();
        let sel = CellStyle::overlay_selected();
        let hdr = CellStyle::status_accent();

        for r in 0..height {
            let y = top + r;
            for c in left..left + width {
                grid.put_char(y, c, ' ', bg);
            }
        }
        let mut col = grid.put_str(top, left, left + width, " Command: ", hdr);
        col = grid.put_str(top, col, left + width, query, hdr);
        let cursor = Some((top, col.min(left + width - 1)));

        let items = self.filtered_palette(query);
        let visible = height.saturating_sub(1);
        let start = if selected >= visible && visible > 0 {
            selected + 1 - visible
        } else {
            0
        };
        for r in 0..visible {
            let Some(cmd) = items.get(start + r) else {
                break;
            };
            let style = if start + r == selected { sel } else { bg };
            for c in left..left + width {
                grid.put_char(top + 1 + r, c, ' ', style);
            }
            let text = if cmd.shortcut.is_empty() || width < 32 {
                format!(" {}", cmd.label)
            } else {
                format!(
                    " {:<width$}{}",
                    cmd.label,
                    cmd.shortcut,
                    width = width.saturating_sub(cmd.shortcut.len() + 2)
                )
            };
            grid.put_str(top + 1 + r, left, left + width, &text, style);
        }
        cursor
    }
}

/// Parse `path`, `path:line` or `path:line:col` arguments.
///
/// Only splits trailing `:num` suffixes when the full literal string does not
/// already exist as a file on disk.
pub fn parse_file_location(arg: &str) -> (String, Option<usize>, Option<usize>) {
    if fe_ulib::fs::exists(arg) {
        return (String::from(arg), None, None);
    }
    let parts: Vec<&str> = arg.rsplitn(3, ':').collect();
    if parts.len() == 3
        && let (Ok(col), Ok(line)) = (parts[0].parse::<usize>(), parts[1].parse::<usize>())
        && !parts[2].is_empty()
    {
        return (String::from(parts[2]), Some(line.max(1)), Some(col.max(1)));
    }
    if parts.len() >= 2
        && let Ok(line) = parts[0].parse::<usize>()
    {
        let prefix = &arg[..arg.len() - parts[0].len() - 1];
        if !prefix.is_empty() {
            return (String::from(prefix), Some(line.max(1)), None);
        }
    }
    (String::from(arg), None, None)
}

fn char_display_width(ch: char, vcol: usize) -> usize {
    if ch == '\t' {
        TAB_WIDTH - (vcol % TAB_WIDTH)
    } else if ch.is_control() {
        1
    } else {
        char_width(ch)
    }
}

fn visual_width_of(s: &str) -> usize {
    let mut vcol = 0usize;
    for ch in s.chars() {
        vcol += char_display_width(ch, vcol);
    }
    vcol
}

fn byte_offset_for_vcol(line: &str, target_vcol: usize) -> usize {
    let mut vcol = 0usize;
    for (idx, ch) in line.char_indices() {
        let w = char_display_width(ch, vcol);
        if vcol + w > target_vcol {
            return idx;
        }
        vcol += w;
    }
    line.len()
}

fn wrap_line_segments(line: &str, max_cols: usize) -> Vec<(usize, usize)> {
    if line.is_empty() {
        return vec![(0, 0)];
    }
    let limit = max_cols.max(1);
    let mut out = Vec::new();
    let mut seg_start = 0usize;
    let mut vcol = 0usize;
    for (idx, ch) in line.char_indices() {
        let w = char_display_width(ch, vcol);
        if vcol > 0 && vcol + w > limit {
            out.push((seg_start, idx));
            seg_start = idx;
            vcol = 0;
        }
        vcol += char_display_width(ch, vcol);
    }
    out.push((seg_start, line.len()));
    out
}

fn digit_count(mut n: usize) -> usize {
    let mut d = 1;
    while n >= 10 {
        n /= 10;
        d += 1;
    }
    d
}

fn resolve_cell_style(
    abs_byte: usize,
    tok_kind: TokenKind,
    selection: Option<(usize, usize)>,
    matches: &[SearchMatch],
    current_replace: Option<SearchMatch>,
    brackets: Option<(usize, usize)>,
) -> CellStyle {
    if let Some(m) = current_replace
        && abs_byte >= m.start
        && abs_byte < m.end
    {
        return CellStyle::search_current();
    }
    if let Some((s, e)) = selection
        && abs_byte >= s
        && abs_byte < e
    {
        return CellStyle::selection();
    }
    if matches
        .iter()
        .any(|m| abs_byte >= m.start && abs_byte < m.end)
    {
        return CellStyle::search_match();
    }
    if let Some((a, b)) = brackets
        && (abs_byte == a || abs_byte == b)
    {
        return CellStyle::bracket_match();
    }
    let mut s = CellStyle::for_token(tok_kind);
    s.bg = CellStyle::surface().bg;
    s
}

/// Find the matching partner bracket for a bracket at or immediately before `cursor`.
pub fn find_matching_bracket(buffer: &TextBuffer, cursor: usize) -> Option<(usize, usize)> {
    let rope = buffer.rope();
    let probe = |pos: usize| -> Option<(usize, u8, u8, bool)> {
        match rope.byte_at(pos)? {
            b'(' => Some((pos, b'(', b')', true)),
            b'[' => Some((pos, b'[', b']', true)),
            b'{' => Some((pos, b'{', b'}', true)),
            b')' => Some((pos, b')', b'(', false)),
            b']' => Some((pos, b']', b'[', false)),
            b'}' => Some((pos, b'}', b'{', false)),
            _ => None,
        }
    };
    let (start_pos, open, close, forward) =
        probe(cursor).or_else(|| if cursor > 0 { probe(cursor - 1) } else { None })?;
    let mut depth = 1usize;
    if forward {
        let max_pos = (start_pos + BRACKET_SCAN_LIMIT).min(rope.len_bytes());
        let mut p = start_pos + 1;
        while p < max_pos {
            match rope.byte_at(p) {
                Some(b) if b == open => depth += 1,
                Some(b) if b == close => {
                    depth -= 1;
                    if depth == 0 {
                        return Some((start_pos, p));
                    }
                }
                _ => {}
            }
            p += 1;
        }
    } else {
        let min_pos = start_pos.saturating_sub(BRACKET_SCAN_LIMIT);
        let mut p = start_pos;
        while p > min_pos {
            p -= 1;
            match rope.byte_at(p) {
                Some(b) if b == open => depth += 1,
                Some(b) if b == close => {
                    depth -= 1;
                    if depth == 0 {
                        return Some((p, start_pos));
                    }
                }
                _ => {}
            }
        }
    }
    None
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CharClass {
    Word,
    Space,
    Punct,
}

fn char_class(c: char) -> CharClass {
    if c.is_alphanumeric() || c == '_' {
        CharClass::Word
    } else if c.is_whitespace() {
        CharClass::Space
    } else {
        CharClass::Punct
    }
}

fn prev_word_boundary(buffer: &TextBuffer, offset: usize) -> usize {
    let rope = buffer.rope();
    let mut pos = rope.floor_char_boundary(offset);
    if pos == 0 {
        return 0;
    }
    // Skip trailing whitespace first.
    while pos > 0 {
        let prev = rope.prev_char_boundary(pos);
        if rope.char_at(prev).is_some_and(char::is_whitespace) {
            pos = prev;
        } else {
            break;
        }
    }
    if pos == 0 {
        return 0;
    }
    let prev = rope.prev_char_boundary(pos);
    let target = rope.char_at(prev).map_or(CharClass::Punct, char_class);
    pos = prev;
    while pos > 0 {
        let p = rope.prev_char_boundary(pos);
        if rope.char_at(p).map(char_class) == Some(target) {
            pos = p;
        } else {
            break;
        }
    }
    pos
}

fn next_word_boundary(buffer: &TextBuffer, offset: usize) -> usize {
    let rope = buffer.rope();
    let len = rope.len_bytes();
    let mut pos = rope.floor_char_boundary(offset);
    if pos >= len {
        return len;
    }
    let first = rope.char_at(pos).map_or(CharClass::Punct, char_class);
    while pos < len && rope.char_at(pos).map(char_class) == Some(first) {
        pos = rope.next_char_boundary(pos);
    }
    while pos < len && rope.char_at(pos).is_some_and(char::is_whitespace) {
        pos = rope.next_char_boundary(pos);
    }
    pos
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::Modifiers;

    fn key(code: KeyCode, mods: Modifiers) -> InputEvent {
        InputEvent::Key(KeyEvent::new(code, mods))
    }

    #[test]
    fn editing_commands_work_end_to_end() {
        let mut tab = Tab::empty();
        tab.language = Language::Rust;
        tab.buffer = TextBuffer::from_raw_str("fn main() {\n    let a = 1;\n}\n");
        tab.buffer.mark_saved();
        let mut ed = Editor::new(vec![tab], 24, 80);

        // Bracket match on `{`.
        ed.tab_mut().cursor = 10;
        assert_eq!(find_matching_bracket(&ed.tab().buffer, 10), Some((10, 27)));

        // Move to line 2 and duplicate it with Ctrl-D.
        ed.tab_mut().goto_line_col(2, 5);
        ed.handle_event(key(KeyCode::Char('d'), Modifiers::CTRL), 100);
        assert_eq!(
            ed.tab().buffer.to_string_lf(),
            "fn main() {\n    let a = 1;\n    let a = 1;\n}\n"
        );

        // Toggle comment with Ctrl-/.
        ed.handle_event(key(KeyCode::Char('/'), Modifiers::CTRL), 200);
        assert_eq!(
            ed.tab().buffer.to_string_lf(),
            "fn main() {\n    let a = 1;\n    // let a = 1;\n}\n"
        );
        // Toggle comment off again.
        ed.handle_event(key(KeyCode::Char('/'), Modifiers::CTRL), 300);
        assert_eq!(
            ed.tab().buffer.to_string_lf(),
            "fn main() {\n    let a = 1;\n    let a = 1;\n}\n"
        );

        // Move line up with Alt-Up.
        ed.handle_event(key(KeyCode::Up, Modifiers::ALT), 400);
        assert_eq!(ed.tab().buffer.line_text(1), "    let a = 1;");

        // Undo back to clean state.
        for _ in 0..4 {
            ed.handle_event(key(KeyCode::Char('z'), Modifiers::CTRL), 500);
        }
        assert!(!ed.tab().buffer.is_modified());
        assert_eq!(
            ed.tab().buffer.to_string_lf(),
            "fn main() {\n    let a = 1;\n}\n"
        );
    }

    #[test]
    fn small_20x6_terminal_renders_cleanly_without_panicking() {
        let mut tab = Tab::empty();
        tab.buffer = TextBuffer::from_raw_str("hello world this is a very long line\nsecond\n");
        let mut ed = Editor::new(vec![tab], 6, 20);
        let out = ed.render();
        assert!(!out.is_empty());
        // Toggle soft wrap, help overlay and command palette at 20x6.
        ed.soft_wrap = true;
        assert!(!ed.render().is_empty());
        ed.handle_event(key(KeyCode::F(1), Modifiers::NONE), 10);
        assert!(!ed.render().is_empty());
        ed.handle_event(key(KeyCode::Escape, Modifiers::NONE), 20);
        ed.handle_event(key(KeyCode::Char('p'), Modifiers::CTRL), 30);
        assert!(!ed.render().is_empty());
    }

    #[test]
    fn parse_file_line_col_handles_variants() {
        assert_eq!(
            parse_file_location("nonexistent.rs:12:5"),
            (String::from("nonexistent.rs"), Some(12), Some(5))
        );
        assert_eq!(
            parse_file_location("nonexistent.rs:42"),
            (String::from("nonexistent.rs"), Some(42), None)
        );
        assert_eq!(
            parse_file_location("plain.txt"),
            (String::from("plain.txt"), None, None)
        );
    }
}
