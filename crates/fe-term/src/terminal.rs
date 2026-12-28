//! The terminal itself: its state, settings and the main entry points.

use crate::cell::{Cell, Row, Style};
use crate::history::{History, Packer};
use crate::links::Links;
use crate::palette::Palette;
use crate::parser::Parser;
use crate::select::Selection;
use crate::view::Damage;
use alloc::collections::VecDeque;
use alloc::string::String;
use alloc::vec::Vec;

/// Largest number of lines of a screen.
pub const MAX_ROWS: usize = 1000;
/// Largest number of columns of a screen.
pub const MAX_COLS: usize = 1000;

/// Replies kept until [`Terminal::take_replies`] is called.
const MAX_REPLY_BYTES: usize = 64 * 1024;

/// Shape of the cursor.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CursorShape {
    /// The whole cell.
    #[default]
    Block,
    /// A line under the cell.
    Underline,
    /// A line at the left of the cell.
    Bar,
}

/// Which mouse actions the program wants to hear about.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MouseMode {
    /// None. The mouse belongs to the terminal.
    #[default]
    Off,
    /// Button presses only (mode 9).
    Press,
    /// Presses, releases and the wheel (mode 1000).
    PressRelease,
    /// Also movement while a button is held (mode 1002).
    Drag,
    /// All movement (mode 1003).
    Motion,
}

/// The modes a program can switch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Modes {
    /// Cursor keys send application sequences.
    pub app_cursor: bool,
    /// The keypad sends application sequences.
    pub app_keypad: bool,
    /// The whole screen is shown in reverse video.
    pub reverse_screen: bool,
    /// Cursor positions count from the top margin.
    pub origin: bool,
    /// Text continues on the next line at the right edge.
    pub autowrap: bool,
    /// Backspace at the left edge goes back to the line above.
    pub reverse_wrap: bool,
    /// Keys repeat when held.
    pub auto_repeat: bool,
    /// The cursor is shown.
    pub cursor_visible: bool,
    /// Printing moves the rest of the line to the right.
    pub insert: bool,
    /// Line feed also returns the carriage, and Enter sends both.
    pub newline: bool,
    /// Pasted text is marked so the program can tell it from typing.
    pub bracketed_paste: bool,
    /// The program wants to know when the window gains or loses focus.
    pub focus_events: bool,
    /// Mouse reporting.
    pub mouse: MouseMode,
    /// Mouse reports use the SGR form (mode 1006).
    pub sgr_mouse: bool,
    /// The wheel sends cursor keys on the alternate screen (mode 1007).
    pub alternate_scroll: bool,
    /// The program is drawing and asks not to show half finished frames.
    pub synchronized: bool,
}

impl Modes {
    pub(crate) fn new(config: &Config) -> Modes {
        Modes {
            app_cursor: false,
            app_keypad: false,
            reverse_screen: false,
            origin: false,
            autowrap: true,
            reverse_wrap: false,
            auto_repeat: true,
            cursor_visible: true,
            insert: false,
            newline: false,
            bracketed_paste: false,
            focus_events: false,
            mouse: MouseMode::Off,
            sgr_mouse: false,
            alternate_scroll: config.alternate_scroll,
            synchronized: false,
        }
    }
}

/// Settings fixed when the terminal is made.
#[derive(Clone, Debug)]
pub struct Config {
    /// Lines of the screen, 1 to [`MAX_ROWS`].
    pub rows: usize,
    /// Columns of the screen, 1 to [`MAX_COLS`].
    pub cols: usize,
    /// Most lines kept above the screen.
    pub scrollback_lines: usize,
    /// Most memory the lines above the screen may take.
    pub scrollback_bytes: usize,
    /// Let programs put text on the clipboard (OSC 52).
    pub allow_clipboard_write: bool,
    /// Initial state of mode 1007.
    pub alternate_scroll: bool,
    /// Cursor shape until a program chooses another.
    pub cursor_shape: CursorShape,
    /// Whether that cursor blinks.
    pub cursor_blink: bool,
    /// Characters that end a word when selecting by word, besides white space.
    pub word_separators: String,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            rows: 24,
            cols: 80,
            scrollback_lines: 10_000,
            scrollback_bytes: 32 * 1024 * 1024,
            allow_clipboard_write: false,
            alternate_scroll: true,
            cursor_shape: CursorShape::Block,
            cursor_blink: true,
            word_separators: String::from("\"'`()[]{}<>|,;│"),
        }
    }
}

/// Something that happened that the window should act on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// Ring the bell.
    Bell,
    /// The window title changed. Empty means the default title.
    Title(String),
    /// The program told its working directory (OSC 7). This is a path that
    /// came from the program and may not exist.
    WorkingDirectory(String),
    /// Put text on the clipboard (OSC 52). Only when the configuration allows it.
    ClipboardWrite {
        /// True for the primary selection, false for the clipboard.
        primary: bool,
        /// The text to store.
        text: String,
    },
    /// A palette or default colour changed. Draw everything again.
    ColorsChanged,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Charset {
    #[default]
    Ascii,
    /// DEC special graphics, the line drawing characters.
    Graphics,
    /// British: the number sign is a pound sign.
    British,
}

/// The four character sets and which of them is in use.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Charsets {
    pub sets: [Charset; 4],
    pub active: usize,
    /// Set used for the next character only.
    pub single: Option<usize>,
}

impl Charsets {
    pub fn is_plain(&self) -> bool {
        self.single.is_none() && self.sets[self.active] == Charset::Ascii
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Cursor {
    pub row: usize,
    pub col: usize,
    /// The last column has been written and the next character goes to the
    /// next line.
    pub pending_wrap: bool,
}

/// What DECSC saves.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct SavedCursor {
    pub cursor: Cursor,
    pub pen: Style,
    pub charsets: Charsets,
    pub origin: bool,
}

/// A terminal emulator.
///
/// Give it the output of the program with [`Terminal::feed`], then send
/// [`Terminal::take_replies`] back to the program, handle
/// [`Terminal::take_events`] and redraw the lines of [`Terminal::take_damage`].
pub struct Terminal {
    pub(crate) parser: Parser,
    pub(crate) config: Config,
    pub(crate) rows: usize,
    pub(crate) cols: usize,
    /// The screen being shown.
    pub(crate) grid: VecDeque<Row>,
    /// The other screen: the alternate one, or the main one while the
    /// alternate one is shown.
    pub(crate) other: VecDeque<Row>,
    pub(crate) on_alt: bool,
    pub(crate) history: History,
    pub(crate) packer: Packer,
    pub(crate) cursor: Cursor,
    pub(crate) pen: Style,
    pub(crate) charsets: Charsets,
    /// Saved cursors of the main and of the alternate screen.
    pub(crate) saved: [Option<SavedCursor>; 2],
    pub(crate) top: usize,
    pub(crate) bottom: usize,
    pub(crate) tabs: Vec<bool>,
    pub(crate) modes: Modes,
    pub(crate) cursor_shape: CursorShape,
    pub(crate) cursor_blink: bool,
    /// The colours of the theme, which resets go back to.
    pub(crate) base_palette: Palette,
    pub(crate) palette: Palette,
    pub(crate) title: String,
    pub(crate) title_stack: Vec<String>,
    pub(crate) cwd: Option<String>,
    pub(crate) links: Links,
    pub(crate) replies: Vec<u8>,
    pub(crate) events: Vec<Event>,
    pub(crate) damage: Damage,
    /// Lines the view is scrolled back from the bottom.
    pub(crate) view_offset: usize,
    pub(crate) selection: Option<Selection>,
    /// Last printed character, for the repeat function.
    pub(crate) last_char: Option<char>,
    pub(crate) cell_pixels: (u16, u16),
    /// Cell and buttons of the last mouse movement that was reported.
    pub(crate) last_motion: Option<(usize, usize, u8)>,
}

impl Terminal {
    /// A terminal of the given size with default settings.
    pub fn new(rows: usize, cols: usize) -> Terminal {
        Terminal::with_config(Config {
            rows,
            cols,
            ..Config::default()
        })
    }

    /// A terminal with the given settings. The size is limited to the range
    /// 1 to [`MAX_ROWS`] by 1 to [`MAX_COLS`].
    pub fn with_config(mut config: Config) -> Terminal {
        config.rows = config.rows.clamp(1, MAX_ROWS);
        config.cols = config.cols.clamp(1, MAX_COLS);
        let (rows, cols) = (config.rows, config.cols);
        let screen = || (0..rows).map(|_| Row::new(cols, Cell::default())).collect();
        Terminal {
            parser: Parser::default(),
            rows,
            cols,
            grid: screen(),
            other: screen(),
            on_alt: false,
            history: History::new(config.scrollback_lines, config.scrollback_bytes),
            packer: Packer::default(),
            cursor: Cursor::default(),
            pen: Style::default(),
            charsets: Charsets::default(),
            saved: [None; 2],
            top: 0,
            bottom: rows - 1,
            tabs: default_tabs(0, cols),
            modes: Modes::new(&config),
            cursor_shape: config.cursor_shape,
            cursor_blink: config.cursor_blink,
            base_palette: Palette::default(),
            palette: Palette::default(),
            title: String::new(),
            title_stack: Vec::new(),
            cwd: None,
            links: Links::default(),
            replies: Vec::new(),
            events: Vec::new(),
            damage: Damage::new(rows),
            view_offset: 0,
            selection: None,
            last_char: None,
            cell_pixels: (0, 0),
            last_motion: None,
            config,
        }
    }

    /// Process output of the program. The bytes may be split anywhere.
    pub fn feed(&mut self, bytes: &[u8]) {
        let mut parser = core::mem::take(&mut self.parser);
        parser.advance(self, bytes);
        self.parser = parser;
    }

    /// Bytes to send back to the program, answers to its questions.
    pub fn take_replies(&mut self) -> Vec<u8> {
        core::mem::take(&mut self.replies)
    }

    /// What happened since the last call.
    pub fn take_events(&mut self) -> Vec<Event> {
        core::mem::take(&mut self.events)
    }

    /// Lines of the screen.
    pub fn rows(&self) -> usize {
        self.rows
    }

    /// Columns of the screen.
    pub fn cols(&self) -> usize {
        self.cols
    }

    /// The current modes.
    pub fn modes(&self) -> Modes {
        self.modes
    }

    /// True while the alternate screen is shown.
    pub fn alternate_screen(&self) -> bool {
        self.on_alt
    }

    /// Row and column of the cursor on the screen, counted from 0.
    pub fn cursor_position(&self) -> (usize, usize) {
        (self.cursor.row, self.cursor.col)
    }

    /// The window title the program chose, empty if it chose none.
    pub fn title(&self) -> &str {
        &self.title
    }

    /// The directory the program last reported with OSC 7.
    pub fn working_directory(&self) -> Option<&str> {
        self.cwd.as_deref()
    }

    /// The address of the hyperlink with this number, see [`Style::link`].
    /// Very old links are forgotten.
    pub fn hyperlink(&self, link: u32) -> Option<&str> {
        self.links.uri(link)
    }

    /// The colours to draw with.
    pub fn palette(&self) -> &Palette {
        &self.palette
    }

    /// Set the colours of the theme. Colours that programs changed are
    /// replaced too.
    pub fn set_palette(&mut self, palette: Palette) {
        self.base_palette = palette.clone();
        self.palette = palette;
        self.damage.mark_all();
    }

    /// Tell the size of one cell in pixels, which programs can ask for.
    pub fn set_cell_pixels(&mut self, width: u16, height: u16) {
        self.cell_pixels = (width, height);
    }

    /// Change the limits of the scrollback.
    pub fn set_scrollback_limit(&mut self, lines: usize, bytes: usize) {
        self.config.scrollback_lines = lines;
        self.config.scrollback_bytes = bytes;
        if self.history.set_limits(lines, bytes) > 0 {
            self.view_offset = self.view_offset.min(self.history.len());
            self.damage.mark_all();
        }
    }

    /// Lines kept above the screen.
    pub fn history_len(&self) -> usize {
        self.history.len()
    }

    /// Memory the scrollback takes, in bytes.
    pub fn history_bytes(&self) -> usize {
        self.history.bytes()
    }

    /// The text of the screen, one line per row without trailing blanks. Meant
    /// for tests and debugging, it ignores the view offset.
    pub fn dump(&self) -> String {
        let mut s = String::new();
        for (i, row) in self.grid.iter().enumerate() {
            if i > 0 {
                s.push('\n');
            }
            s.push_str(&row.text());
        }
        s
    }

    /// Like [`Terminal::dump`], with the scrollback lines first.
    pub fn dump_all(&self) -> String {
        let mut s = String::new();
        for i in 0..self.history.len() {
            if let Some(line) = self.history.get(i) {
                s.push_str(&line.to_row(self.cols).text());
                s.push('\n');
            }
        }
        s + &self.dump()
    }

    pub(crate) fn reply(&mut self, bytes: &[u8]) {
        if self.replies.len() + bytes.len() <= MAX_REPLY_BYTES {
            self.replies.extend_from_slice(bytes);
        }
    }

    pub(crate) fn event(&mut self, event: Event) {
        // Only the newest of each kind matters, which also keeps the list short.
        // The clipboard and the primary selection are two different things.
        self.events.retain(|e| match (e, &event) {
            (
                Event::ClipboardWrite { primary: a, .. },
                Event::ClipboardWrite { primary: b, .. },
            ) => a != b,
            _ => core::mem::discriminant(e) != core::mem::discriminant(&event),
        });
        self.events.push(event);
    }
}

/// Tab stops every eight columns for the columns `from..cols`.
pub(crate) fn default_tabs(from: usize, cols: usize) -> Vec<bool> {
    (from..cols).map(|c| c % 8 == 0 && c > 0).collect()
}
