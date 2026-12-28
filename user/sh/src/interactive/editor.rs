//! Interactive terminal line editor with UTF-8 grapheme editing, Emacs
//! keybindings, kill ring, multiline continuation, history search, inline
//! autosuggestions, completion menu, syntax highlighting, bracketed paste, and
//! window resize handling.

use alloc::collections::BTreeMap;
use fe_ulib::prelude::*;
use fe_ulib::{Errno, poll, signal, term};
use fe_util::text::width::{char_width, str_width};

use crate::interactive::complete::{self, Candidate, QuoteMode};
use crate::interactive::highlight;
use crate::interactive::prompt::{self, RenderedPrompt};
use crate::os;
use crate::parse;
use crate::shell::Shell;

const MAX_KILL_RING: usize = 32;
const MAX_PASTE_BYTES: usize = 1 << 20;
const MAX_MENU_ROWS: usize = 8;

/// Outcome of reading one complete command from the line editor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadOutcome {
    /// A syntactically complete command line (possibly spanning multiple lines).
    Line(String),
    /// Cancelled by `Ctrl-C`.
    Interrupted,
    /// Interrupted by a notified OS signal other than `SIGWINCH`, returned so
    /// the REPL can leave raw mode and dispatch any installed trap.
    Signal(i32),
    /// End of input (`Ctrl-D` on an empty buffer or closed input stream).
    Eof,
}

/// Decoded terminal input event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Key {
    Char(char),
    Enter,
    AltEnter,
    Tab,
    BackTab,
    Backspace,
    AltBackspace,
    Delete,
    Left,
    Right,
    Up,
    Down,
    Home,
    End,
    CtrlLeft,
    CtrlRight,
    AltLeft,
    AltRight,
    Ctrl(char),
    AltChar(char),
    Escape,
    Paste(String),
    Resize,
    Signal(i32),
    Eof,
    Unknown,
}

/// Bounded Emacs kill ring supporting `Ctrl-Y` yank and `Alt-Y` yank-pop.
#[derive(Debug, Default, Clone)]
pub struct KillRing {
    entries: Vec<String>,
    cursor: usize,
}

impl KillRing {
    /// Record killed text, optionally merging with the previous kill entry.
    pub fn push(&mut self, text: String, merge: bool, prepend: bool) {
        if text.is_empty() {
            return;
        }
        if merge && let Some(last) = self.entries.last_mut() {
            if prepend {
                let mut combined = text;
                combined.push_str(last);
                *last = combined;
            } else {
                last.push_str(&text);
            }
            self.cursor = self.entries.len() - 1;
            return;
        }
        if self.entries.len() >= MAX_KILL_RING {
            self.entries.remove(0);
        }
        self.entries.push(text);
        self.cursor = self.entries.len() - 1;
    }

    /// Most recently killed text.
    pub fn yank(&mut self) -> Option<&str> {
        if self.entries.is_empty() {
            return None;
        }
        self.cursor = self.entries.len() - 1;
        self.entries.get(self.cursor).map(String::as_str)
    }

    /// Cycle backward through older kill ring entries.
    pub fn yank_pop(&mut self) -> Option<&str> {
        if self.entries.is_empty() {
            return None;
        }
        self.cursor = if self.cursor == 0 {
            self.entries.len() - 1
        } else {
            self.cursor - 1
        };
        self.entries.get(self.cursor).map(String::as_str)
    }
}

/// RAII guard enabling terminal raw mode and bracketed paste, restoring both
/// cleanly on drop.
struct TerminalGuard {
    _raw: term::RawMode,
    out_fd: i32,
}

impl TerminalGuard {
    fn enter(in_fd: i32, out_fd: i32) -> fe_ulib::Result<Self> {
        let raw = term::RawMode::enable(&in_fd)?;
        let _ = os::write_all(out_fd, b"\x1b[?2004h");
        Ok(Self { _raw: raw, out_fd })
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = os::write_all(self.out_fd, b"\x1b[?2004l\x1b[?25h");
    }
}

enum ByteRead {
    Byte(u8),
    Timeout,
    Resize,
    Signal(i32),
    Eof,
}

struct InputReader {
    in_fd: i32,
    out_fd: i32,
    pending: Vec<u8>,
    last_size: (u16, u16),
}

impl InputReader {
    fn new(in_fd: i32, out_fd: i32) -> Self {
        let size = query_size(out_fd, in_fd);
        Self {
            in_fd,
            out_fd,
            pending: Vec::new(),
            last_size: size,
        }
    }

    fn size(&self) -> (u16, u16) {
        self.last_size
    }

    fn refresh_size(&mut self) -> bool {
        let now = query_size(self.out_fd, self.in_fd);
        if now != self.last_size {
            self.last_size = now;
            true
        } else {
            false
        }
    }

    fn read_byte(&mut self, max_wait: Option<Duration>) -> ByteRead {
        if !self.pending.is_empty() {
            return ByteRead::Byte(self.pending.remove(0));
        }

        let start = fe_ulib::time::Instant::now();
        loop {
            if let Some(sig) = signal::take() {
                if sig == signal::SIGWINCH {
                    self.refresh_size();
                    return ByteRead::Resize;
                }
                return ByteRead::Signal(sig);
            }
            if self.refresh_size() {
                return ByteRead::Resize;
            }

            let slice = match max_wait {
                Some(limit) => {
                    let elapsed = start.elapsed();
                    if elapsed >= limit {
                        return ByteRead::Timeout;
                    }
                    (limit - elapsed).min(Duration::from_millis(50))
                }
                None => Duration::from_millis(50),
            };

            match poll::wait_readable(&self.in_fd, Some(slice)) {
                Ok(true) => {
                    let mut buf = [0u8; 256];
                    match os::read(self.in_fd, &mut buf) {
                        Ok(0) => return ByteRead::Eof,
                        Ok(n) => {
                            self.pending.extend_from_slice(&buf[..n]);
                            return ByteRead::Byte(self.pending.remove(0));
                        }
                        Err(Errno::EINTR) | Err(Errno::EAGAIN) => continue,
                        Err(_) => return ByteRead::Eof,
                    }
                }
                Ok(false) => {
                    if let Some(limit) = max_wait
                        && start.elapsed() >= limit
                    {
                        return ByteRead::Timeout;
                    }
                }
                Err(Errno::EINTR) => continue,
                Err(_) => return ByteRead::Eof,
            }
        }
    }

    fn read_key(&mut self) -> Key {
        let first = match self.read_byte(None) {
            ByteRead::Byte(b) => b,
            ByteRead::Resize => return Key::Resize,
            ByteRead::Signal(sig) => return Key::Signal(sig),
            ByteRead::Eof | ByteRead::Timeout => return Key::Eof,
        };

        match first {
            b'\r' | b'\n' => Key::Enter,
            b'\t' => Key::Tab,
            0x7f | 0x08 => Key::Backspace,
            0x1b => self.read_escape(),
            0x01..=0x1a => Key::Ctrl((first - 1 + b'a') as char),
            0x20..=0x7e => Key::Char(first as char),
            b if b >= 0x80 => self.read_utf8(b),
            _ => Key::Unknown,
        }
    }

    fn read_utf8(&mut self, first: u8) -> Key {
        let expected = if first & 0b1110_0000 == 0b1100_0000 {
            2
        } else if first & 0b1111_0000 == 0b1110_0000 {
            3
        } else if first & 0b1111_1000 == 0b1111_0000 {
            4
        } else {
            return Key::Unknown;
        };

        let mut bytes = [0u8; 4];
        bytes[0] = first;
        for slot in bytes.iter_mut().take(expected).skip(1) {
            match self.read_byte(Some(Duration::from_millis(50))) {
                ByteRead::Byte(b) => *slot = b,
                ByteRead::Signal(sig) => return Key::Signal(sig),
                _ => return Key::Unknown,
            }
        }
        match core::str::from_utf8(&bytes[..expected]) {
            Ok(s) => s.chars().next().map_or(Key::Unknown, Key::Char),
            Err(_) => Key::Unknown,
        }
    }

    fn read_escape(&mut self) -> Key {
        let second = match self.read_byte(Some(Duration::from_millis(25))) {
            ByteRead::Byte(b) => b,
            ByteRead::Timeout => return Key::Escape,
            ByteRead::Resize => return Key::Resize,
            ByteRead::Signal(sig) => return Key::Signal(sig),
            ByteRead::Eof => return Key::Escape,
        };

        match second {
            b'[' => self.read_csi(),
            b'O' => self.read_ss3(),
            0x7f | 0x08 => Key::AltBackspace,
            b'\r' | b'\n' => Key::AltEnter,
            b if b.is_ascii_graphic() => Key::AltChar((b as char).to_ascii_lowercase()),
            _ => Key::Escape,
        }
    }

    fn read_ss3(&mut self) -> Key {
        let b = match self.read_byte(Some(Duration::from_millis(50))) {
            ByteRead::Byte(b) => b,
            ByteRead::Signal(sig) => return Key::Signal(sig),
            _ => return Key::Escape,
        };
        match b {
            b'A' => Key::Up,
            b'B' => Key::Down,
            b'C' => Key::Right,
            b'D' => Key::Left,
            b'H' => Key::Home,
            b'F' => Key::End,
            b'c' => Key::CtrlRight,
            b'd' => Key::CtrlLeft,
            _ => Key::Unknown,
        }
    }

    fn read_csi(&mut self) -> Key {
        let mut params = Vec::new();
        loop {
            let b = match self.read_byte(Some(Duration::from_millis(50))) {
                ByteRead::Byte(b) => b,
                ByteRead::Signal(sig) => return Key::Signal(sig),
                _ => return Key::Unknown,
            };
            if (0x40..=0x7e).contains(&b) {
                return self.decode_csi(&params, b);
            }
            if params.len() < 32 {
                params.push(b);
            }
        }
    }

    fn decode_csi(&mut self, params: &[u8], final_byte: u8) -> Key {
        match (params, final_byte) {
            (b"", b'A') => Key::Up,
            (b"", b'B') => Key::Down,
            (b"", b'C') => Key::Right,
            (b"", b'D') => Key::Left,
            (b"", b'H') => Key::Home,
            (b"", b'F') => Key::End,
            (b"", b'Z') => Key::BackTab,
            (b"1;5" | b"5", b'C') => Key::CtrlRight,
            (b"1;5" | b"5", b'D') => Key::CtrlLeft,
            (b"1;3" | b"3", b'C') => Key::AltRight,
            (b"1;3" | b"3", b'D') => Key::AltLeft,
            (b"1" | b"7", b'~') => Key::Home,
            (b"4" | b"8", b'~') => Key::End,
            (b"3", b'~') => Key::Delete,
            (b"200", b'~') => self.read_bracketed_paste(),
            _ => Key::Unknown,
        }
    }

    fn read_bracketed_paste(&mut self) -> Key {
        const END_SEQ: &[u8] = b"\x1b[201~";
        let mut data = Vec::new();
        while data.len() < MAX_PASTE_BYTES {
            match self.read_byte(Some(Duration::from_secs(2))) {
                ByteRead::Byte(b) => {
                    data.push(b);
                    if data.ends_with(END_SEQ) {
                        let keep = data.len() - END_SEQ.len();
                        data.truncate(keep);
                        break;
                    }
                }
                ByteRead::Resize => continue,
                ByteRead::Signal(sig) => return Key::Signal(sig),
                ByteRead::Timeout | ByteRead::Eof => break,
            }
        }
        let text = String::from_utf8_lossy(&data);
        let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
        Key::Paste(normalized)
    }
}

fn query_size(out_fd: i32, in_fd: i32) -> (u16, u16) {
    let ws = term::size(&out_fd).or_else(|_| term::size(&in_fd)).ok();
    match ws {
        Some(w) if w.cols > 0 && w.rows > 0 => (w.rows, w.cols),
        _ => (24, 80),
    }
}

#[derive(Debug, Clone)]
struct HistoryBrowse {
    draft: String,
    matches: Vec<usize>,
    pos: usize,
}

#[derive(Debug, Clone)]
struct ReverseSearch {
    saved_buf: String,
    saved_cursor: usize,
    query: String,
    matches: Vec<usize>,
    match_pos: usize,
}

impl ReverseSearch {
    fn current_entry<'a>(&self, shell: &'a Shell) -> Option<&'a str> {
        let &idx = self.matches.get(self.match_pos)?;
        shell.history.get(idx)
    }
}

#[derive(Debug, Clone)]
struct CompletionMenu {
    original_buf: String,
    original_cursor: usize,
    replace_start: usize,
    replace_len: usize,
    quote: QuoteMode,
    candidates: Vec<Candidate>,
    selected: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LastAction {
    Other,
    Kill,
    Yank { start: usize, len: usize },
}

/// Interactive line editor operating over an input and output file descriptor.
pub struct LineEditor {
    in_fd: i32,
    out_fd: i32,
    kill_ring: KillRing,
}

impl LineEditor {
    /// Create a line editor bound to `in_fd` (typically stdin) and `out_fd`
    /// (typically stderr or stdout).
    pub fn new(in_fd: i32, out_fd: i32) -> Self {
        Self {
            in_fd,
            out_fd,
            kill_ring: KillRing::default(),
        }
    }

    /// Read one syntactically complete command from the terminal.
    pub fn read_command(&mut self, shell: &mut Shell) -> ReadOutcome {
        let _guard = match TerminalGuard::enter(self.in_fd, self.out_fd) {
            Ok(g) => g,
            Err(_) => return read_non_tty_command(self.in_fd, self.out_fd, shell),
        };

        let _ = signal::notify(signal::SIGWINCH);
        let ps1_spec = shell
            .vars
            .value("PS1")
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| prompt::default_ps1(shell.status));
        let ps2_spec = shell
            .vars
            .value("PS2")
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| prompt::default_ps2().to_owned());

        let ps1 = prompt::render_prompt(shell, &ps1_spec).unwrap_or_else(|_| RenderedPrompt {
            text: "$ ".into(),
            prefix_lines: String::new(),
            last_line: "$ ".into(),
            last_line_width: 2,
        });
        let ps2 = prompt::render_prompt(shell, &ps2_spec).unwrap_or_else(|_| RenderedPrompt {
            text: "> ".into(),
            prefix_lines: String::new(),
            last_line: "> ".into(),
            last_line_width: 2,
        });

        let mut reader = InputReader::new(self.in_fd, self.out_fd);
        let mut state = EditState::new(ps1, ps2);

        if !state.ps1.prefix_lines.is_empty() {
            let prefix_crlf = state.ps1.prefix_lines.replace('\n', "\r\n");
            let _ = os::write_all(self.out_fd, prefix_crlf.as_bytes());
        }
        state.render(shell, self.out_fd, reader.size());

        loop {
            let key = reader.read_key();
            match state.handle_key(shell, &mut self.kill_ring, key, self.out_fd, reader.size()) {
                StepResult::Continue => {
                    state.render(shell, self.out_fd, reader.size());
                }
                StepResult::RedrawFull => {
                    let _ = os::write_all(self.out_fd, b"\x1b[2J\x1b[H");
                    if !state.ps1.prefix_lines.is_empty() {
                        let prefix_crlf = state.ps1.prefix_lines.replace('\n', "\r\n");
                        let _ = os::write_all(self.out_fd, prefix_crlf.as_bytes());
                    }
                    state.prev_cursor_row = 0;
                    state.render(shell, self.out_fd, reader.size());
                }
                StepResult::Done(outcome) => return outcome,
            }
        }
    }
}

pub(crate) enum StepResult {
    Continue,
    RedrawFull,
    Done(ReadOutcome),
}

/// Core editing state machine, kept decoupled from raw fd polling so unit tests
/// can exercise every editing operation deterministically.
pub(crate) struct EditState {
    pub(crate) buf: String,
    pub(crate) cursor: usize,
    ps1: RenderedPrompt,
    ps2: RenderedPrompt,
    prev_cursor_row: usize,
    prev_cols: u16,
    history_browse: Option<HistoryBrowse>,
    rsearch: Option<ReverseSearch>,
    menu: Option<CompletionMenu>,
    last_action: LastAction,
}

impl EditState {
    pub(crate) fn new(ps1: RenderedPrompt, ps2: RenderedPrompt) -> Self {
        Self {
            buf: String::new(),
            cursor: 0,
            ps1,
            ps2,
            prev_cursor_row: 0,
            prev_cols: 80,
            history_browse: None,
            rsearch: None,
            menu: None,
            last_action: LastAction::Other,
        }
    }

    pub(crate) fn handle_key(
        &mut self,
        shell: &Shell,
        kill_ring: &mut KillRing,
        key: Key,
        out_fd: i32,
        term_size: (u16, u16),
    ) -> StepResult {
        if matches!(key, Key::Resize) {
            self.adjust_cursor_row_for_resize(term_size.1);
            return StepResult::Continue;
        }
        if let Key::Signal(sig) = key {
            return self.handle_signal(shell, sig, out_fd, term_size);
        }
        if matches!(key, Key::Eof) {
            let _ = os::write_all(out_fd, b"\r\n");
            return StepResult::Done(ReadOutcome::Eof);
        }

        // Reverse incremental search mode intercepts input.
        if self.rsearch.is_some() {
            return self.handle_rsearch_key(shell, key, out_fd, term_size);
        }

        // Active completion menu intercepts navigation/selection keys.
        if self.menu.is_some()
            && let Some(res) = self.handle_menu_key(shell, &key, out_fd, term_size)
        {
            return res;
        }

        match key {
            Key::Char(ch) => {
                self.insert_str(&ch.to_string());
                self.last_action = LastAction::Other;
            }
            Key::Paste(text) => {
                self.insert_str(&text);
                self.last_action = LastAction::Other;
            }
            Key::AltEnter => {
                self.insert_str("\n");
                self.last_action = LastAction::Other;
            }
            Key::Enter => {
                return self.handle_enter(shell, out_fd, term_size);
            }
            Key::Ctrl('c') => {
                return self.cancel_line(shell, out_fd, term_size);
            }
            Key::Ctrl('d') => {
                if self.buf.is_empty() {
                    let _ = os::write_all(out_fd, b"\r\n");
                    return StepResult::Done(ReadOutcome::Eof);
                }
                self.delete_forward();
                self.last_action = LastAction::Other;
            }
            Key::Ctrl('l') => {
                self.last_action = LastAction::Other;
                return StepResult::RedrawFull;
            }
            Key::Backspace => {
                self.delete_backward();
                self.last_action = LastAction::Other;
            }
            Key::Delete => {
                self.delete_forward();
                self.last_action = LastAction::Other;
            }
            Key::Left | Key::Ctrl('b') => {
                self.cursor = prev_grapheme(&self.buf, self.cursor);
                self.last_action = LastAction::Other;
            }
            Key::Right | Key::Ctrl('f') => {
                if self.cursor == self.buf.len() {
                    if let Some(sug) = self.autosuggestion(shell) {
                        let sug = sug.to_owned();
                        self.insert_str(&sug);
                    }
                } else {
                    self.cursor = next_grapheme(&self.buf, self.cursor);
                }
                self.last_action = LastAction::Other;
            }
            Key::Home | Key::Ctrl('a') => {
                self.move_line_start();
                self.last_action = LastAction::Other;
            }
            Key::End | Key::Ctrl('e') => {
                if self.cursor == self.buf.len() {
                    if let Some(sug) = self.autosuggestion(shell) {
                        let sug = sug.to_owned();
                        self.insert_str(&sug);
                    }
                } else {
                    self.move_line_end();
                }
                self.last_action = LastAction::Other;
            }
            Key::CtrlLeft | Key::AltLeft | Key::AltChar('b') => {
                self.cursor = prev_word(&self.buf, self.cursor);
                self.last_action = LastAction::Other;
            }
            Key::CtrlRight | Key::AltRight | Key::AltChar('f') => {
                self.cursor = next_word(&self.buf, self.cursor);
                self.last_action = LastAction::Other;
            }
            Key::Ctrl('k') => {
                self.kill_to_line_end(kill_ring);
            }
            Key::Ctrl('u') => {
                self.kill_to_line_start(kill_ring);
            }
            Key::Ctrl('w') => {
                self.kill_prev_ws_word(kill_ring);
            }
            Key::AltBackspace => {
                self.kill_prev_alnum_word(kill_ring);
            }
            Key::AltChar('d') => {
                self.kill_next_word(kill_ring);
            }
            Key::Ctrl('y') => {
                if let Some(yanked) = kill_ring.yank().map(ToOwned::to_owned) {
                    let start = self.cursor;
                    let len = yanked.len();
                    self.insert_str(&yanked);
                    self.last_action = LastAction::Yank { start, len };
                }
            }
            Key::AltChar('y') => {
                if let LastAction::Yank { start, len } = self.last_action
                    && start + len <= self.buf.len()
                    && let Some(prev) = kill_ring.yank_pop().map(ToOwned::to_owned)
                {
                    self.buf.replace_range(start..start + len, &prev);
                    self.cursor = start + prev.len();
                    self.history_browse = None;
                    self.last_action = LastAction::Yank {
                        start,
                        len: prev.len(),
                    };
                }
            }
            Key::Ctrl('t') => {
                self.transpose_chars();
                self.last_action = LastAction::Other;
            }
            Key::Up | Key::Ctrl('p') => {
                self.handle_up(shell);
                self.last_action = LastAction::Other;
            }
            Key::Down | Key::Ctrl('n') => {
                self.handle_down(shell);
                self.last_action = LastAction::Other;
            }
            Key::Ctrl('r') => {
                self.start_rsearch(shell);
                self.last_action = LastAction::Other;
            }
            Key::Tab => {
                self.trigger_completion(shell, out_fd);
                self.last_action = LastAction::Other;
            }
            Key::Escape | Key::Ctrl('g') | Key::BackTab | Key::Unknown => {
                self.last_action = LastAction::Other;
            }
            Key::Ctrl(_) | Key::AltChar(_) | Key::Resize | Key::Signal(_) | Key::Eof => {
                self.last_action = LastAction::Other;
            }
        }
        StepResult::Continue
    }

    fn cancel_line(&mut self, shell: &Shell, out_fd: i32, term_size: (u16, u16)) -> StepResult {
        self.menu = None;
        self.rsearch = None;
        // Re-render without suggestions/menu and move past last row before ^C.
        self.cursor = self.buf.len();
        self.render_inner(shell, out_fd, term_size, false);
        let _ = os::write_all(out_fd, b"^C\r\n");
        StepResult::Done(ReadOutcome::Interrupted)
    }

    fn handle_signal(
        &mut self,
        shell: &Shell,
        sig: i32,
        out_fd: i32,
        term_size: (u16, u16),
    ) -> StepResult {
        self.menu = None;
        self.rsearch = None;
        self.cursor = self.buf.len();
        self.render_inner(shell, out_fd, term_size, false);
        if sig == signal::SIGINT {
            let _ = os::write_all(out_fd, b"^C\r\n");
        } else {
            let _ = os::write_all(out_fd, b"\r\n");
        }
        StepResult::Done(ReadOutcome::Signal(sig))
    }

    fn handle_enter(&mut self, shell: &Shell, out_fd: i32, term_size: (u16, u16)) -> StepResult {
        self.menu = None;
        self.history_browse = None;
        self.last_action = LastAction::Other;

        if command_needs_more_lines(&self.buf, &shell.aliases) {
            self.insert_str("\n");
            return StepResult::Continue;
        }

        // Final clean render without dim autosuggestion before committing line.
        self.cursor = self.buf.len();
        self.render_inner(shell, out_fd, term_size, false);
        let _ = os::write_all(out_fd, b"\r\n");
        let line = core::mem::take(&mut self.buf);
        StepResult::Done(ReadOutcome::Line(line))
    }

    fn insert_str(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        self.buf.insert_str(self.cursor, text);
        self.cursor += text.len();
        self.history_browse = None;
    }

    fn delete_backward(&mut self) {
        if self.cursor == 0 {
            return;
        }
        let prev = prev_grapheme(&self.buf, self.cursor);
        self.buf.drain(prev..self.cursor);
        self.cursor = prev;
        self.history_browse = None;
    }

    fn delete_forward(&mut self) {
        if self.cursor >= self.buf.len() {
            return;
        }
        let next = next_grapheme(&self.buf, self.cursor);
        self.buf.drain(self.cursor..next);
        self.history_browse = None;
    }

    fn move_line_start(&mut self) {
        let line_start = self.buf[..self.cursor].rfind('\n').map_or(0, |idx| idx + 1);
        if self.cursor == line_start {
            self.cursor = 0;
        } else {
            self.cursor = line_start;
        }
    }

    fn move_line_end(&mut self) {
        let line_end = self.buf[self.cursor..]
            .find('\n')
            .map_or(self.buf.len(), |rel| self.cursor + rel);
        if self.cursor == line_end {
            self.cursor = self.buf.len();
        } else {
            self.cursor = line_end;
        }
    }

    fn kill_to_line_end(&mut self, kill_ring: &mut KillRing) {
        if self.cursor >= self.buf.len() {
            return;
        }
        let end = match self.buf[self.cursor..].find('\n') {
            Some(0) => self.cursor + 1,
            Some(rel) => self.cursor + rel,
            None => self.buf.len(),
        };
        let killed: String = self.buf.drain(self.cursor..end).collect();
        kill_ring.push(killed, self.last_action == LastAction::Kill, false);
        self.history_browse = None;
        self.last_action = LastAction::Kill;
    }

    fn kill_to_line_start(&mut self, kill_ring: &mut KillRing) {
        if self.cursor == 0 {
            return;
        }
        let line_start = self.buf[..self.cursor].rfind('\n').map_or(0, |idx| idx + 1);
        let start = if line_start == self.cursor {
            self.cursor - 1
        } else {
            line_start
        };
        let killed: String = self.buf.drain(start..self.cursor).collect();
        self.cursor = start;
        kill_ring.push(killed, self.last_action == LastAction::Kill, true);
        self.history_browse = None;
        self.last_action = LastAction::Kill;
    }

    fn kill_prev_ws_word(&mut self, kill_ring: &mut KillRing) {
        if self.cursor == 0 {
            return;
        }
        let mut start = self.cursor;
        while start > 0 {
            let p = prev_char(&self.buf, start);
            let ch = self.buf[p..start].chars().next().unwrap_or(' ');
            if !ch.is_whitespace() {
                break;
            }
            start = p;
        }
        while start > 0 {
            let p = prev_char(&self.buf, start);
            let ch = self.buf[p..start].chars().next().unwrap_or(' ');
            if ch.is_whitespace() {
                break;
            }
            start = p;
        }
        if start < self.cursor {
            let killed: String = self.buf.drain(start..self.cursor).collect();
            self.cursor = start;
            kill_ring.push(killed, self.last_action == LastAction::Kill, true);
            self.history_browse = None;
            self.last_action = LastAction::Kill;
        }
    }

    fn kill_prev_alnum_word(&mut self, kill_ring: &mut KillRing) {
        let start = prev_word(&self.buf, self.cursor);
        if start < self.cursor {
            let killed: String = self.buf.drain(start..self.cursor).collect();
            self.cursor = start;
            kill_ring.push(killed, self.last_action == LastAction::Kill, true);
            self.history_browse = None;
            self.last_action = LastAction::Kill;
        }
    }

    fn kill_next_word(&mut self, kill_ring: &mut KillRing) {
        let end = next_word(&self.buf, self.cursor);
        if end > self.cursor {
            let killed: String = self.buf.drain(self.cursor..end).collect();
            kill_ring.push(killed, self.last_action == LastAction::Kill, false);
            self.history_browse = None;
            self.last_action = LastAction::Kill;
        }
    }

    fn transpose_chars(&mut self) {
        if self.cursor == 0 {
            return;
        }
        let (first_start, first_end, second_end) = if self.cursor == self.buf.len() {
            let second_start = prev_grapheme(&self.buf, self.cursor);
            if second_start == 0 {
                return;
            }
            let first_start = prev_grapheme(&self.buf, second_start);
            (first_start, second_start, self.cursor)
        } else {
            let first_start = prev_grapheme(&self.buf, self.cursor);
            let second_end = next_grapheme(&self.buf, self.cursor);
            (first_start, self.cursor, second_end)
        };
        let first = self.buf[first_start..first_end].to_owned();
        let second = self.buf[first_end..second_end].to_owned();
        let mut swapped = String::with_capacity(first.len() + second.len());
        swapped.push_str(&second);
        swapped.push_str(&first);
        self.buf.replace_range(first_start..second_end, &swapped);
        self.cursor = second_end;
        self.history_browse = None;
    }

    fn handle_up(&mut self, shell: &Shell) {
        // Move up within a multiline buffer before browsing history.
        if let Some(cur_line_start) = self.buf[..self.cursor].rfind('\n') {
            let col_chars = self.buf[cur_line_start + 1..self.cursor].chars().count();
            let prev_line_start = self.buf[..cur_line_start]
                .rfind('\n')
                .map_or(0, |idx| idx + 1);
            let prev_line = &self.buf[prev_line_start..cur_line_start];
            let byte_off = prev_line
                .char_indices()
                .nth(col_chars)
                .map_or(prev_line.len(), |(i, _)| i);
            self.cursor = prev_line_start + byte_off;
            return;
        }

        if let Some(browse) = self.history_browse.as_mut() {
            if browse.pos + 1 < browse.matches.len() {
                browse.pos += 1;
                if let Some(entry) = shell.history.get(browse.matches[browse.pos]) {
                    self.buf = entry.to_owned();
                    self.cursor = self.buf.len();
                }
            }
            return;
        }

        let matches = if self.buf.is_empty() {
            (0..shell.history.len()).rev().collect()
        } else {
            shell.history.search_prefix(&self.buf)
        };
        if matches.is_empty() {
            return;
        }
        let draft = self.buf.clone();
        if let Some(entry) = shell.history.get(matches[0]) {
            self.buf = entry.to_owned();
            self.cursor = self.buf.len();
            self.history_browse = Some(HistoryBrowse {
                draft,
                matches,
                pos: 0,
            });
        }
    }

    fn handle_down(&mut self, shell: &Shell) {
        // Move down within a multiline buffer first.
        if let Some(rel_nl) = self.buf[self.cursor..].find('\n') {
            let cur_line_start = self.buf[..self.cursor].rfind('\n').map_or(0, |idx| idx + 1);
            let col_chars = self.buf[cur_line_start..self.cursor].chars().count();
            let next_line_start = self.cursor + rel_nl + 1;
            let next_line_end = self.buf[next_line_start..]
                .find('\n')
                .map_or(self.buf.len(), |r| next_line_start + r);
            let next_line = &self.buf[next_line_start..next_line_end];
            let byte_off = next_line
                .char_indices()
                .nth(col_chars)
                .map_or(next_line.len(), |(i, _)| i);
            self.cursor = next_line_start + byte_off;
            return;
        }

        let Some(browse) = self.history_browse.as_mut() else {
            return;
        };
        if browse.pos > 0 {
            browse.pos -= 1;
            if let Some(entry) = shell.history.get(browse.matches[browse.pos]) {
                self.buf = entry.to_owned();
                self.cursor = self.buf.len();
            }
        } else {
            let draft = browse.draft.clone();
            self.buf = draft;
            self.cursor = self.buf.len();
            self.history_browse = None;
        }
    }

    fn start_rsearch(&mut self, shell: &Shell) {
        let matches = shell.history.search_substr("");
        self.rsearch = Some(ReverseSearch {
            saved_buf: self.buf.clone(),
            saved_cursor: self.cursor,
            query: String::new(),
            matches,
            match_pos: 0,
        });
    }

    fn handle_rsearch_key(
        &mut self,
        shell: &Shell,
        key: Key,
        out_fd: i32,
        term_size: (u16, u16),
    ) -> StepResult {
        match key {
            Key::Char(ch) => {
                if let Some(rs) = self.rsearch.as_mut() {
                    rs.query.push(ch);
                    rs.matches = shell.history.search_substr(&rs.query);
                    rs.match_pos = 0;
                }
                StepResult::Continue
            }
            Key::Backspace => {
                if let Some(rs) = self.rsearch.as_mut() {
                    rs.query.pop();
                    rs.matches = shell.history.search_substr(&rs.query);
                    rs.match_pos = 0;
                }
                StepResult::Continue
            }
            Key::Ctrl('r') => {
                if let Some(rs) = self.rsearch.as_mut()
                    && !rs.matches.is_empty()
                {
                    rs.match_pos = (rs.match_pos + 1) % rs.matches.len();
                }
                StepResult::Continue
            }
            Key::Ctrl('g') => {
                if let Some(rs) = self.rsearch.take() {
                    self.buf = rs.saved_buf;
                    self.cursor = rs.saved_cursor;
                }
                StepResult::Continue
            }
            Key::Ctrl('c') => self.cancel_line(shell, out_fd, term_size),
            Key::Enter => {
                if let Some(rs) = self.rsearch.take()
                    && let Some(entry) = rs.current_entry(shell)
                {
                    self.buf = entry.to_owned();
                    self.cursor = self.buf.len();
                    self.history_browse = None;
                }
                self.handle_enter(shell, out_fd, term_size)
            }
            Key::Escape | Key::Tab | Key::Right | Key::Left | Key::Home | Key::End => {
                if let Some(rs) = self.rsearch.take()
                    && let Some(entry) = rs.current_entry(shell)
                {
                    self.buf = entry.to_owned();
                    self.cursor = self.buf.len();
                    self.history_browse = None;
                }
                StepResult::Continue
            }
            _ => StepResult::Continue,
        }
    }

    fn trigger_completion(&mut self, shell: &Shell, out_fd: i32) {
        let res = complete::complete(shell, &self.buf, self.cursor);
        if res.candidates.is_empty() {
            let _ = os::write_all(out_fd, b"\x07");
            return;
        }
        if res.candidates.len() == 1 {
            let cand = &res.candidates[0];
            let mut insert = cand.replacement.clone();
            let next_is_ws = self.buf[res.replace_end..]
                .chars()
                .next()
                .is_some_and(char::is_whitespace);
            if cand.append_space && res.quote == QuoteMode::None && !next_is_ws {
                insert.push(' ');
            }
            self.buf
                .replace_range(res.replace_start..res.replace_end, &insert);
            self.cursor = res.replace_start + insert.len();
            self.history_browse = None;
            return;
        }

        let current = &self.buf[res.replace_start..res.replace_end];
        let lcp = complete::longest_common_prefix(&res.candidates);
        if lcp.len() > current.len() && lcp.starts_with(current) {
            self.buf
                .replace_range(res.replace_start..res.replace_end, &lcp);
            self.cursor = res.replace_start + lcp.len();
            self.history_browse = None;
            return;
        }

        // Open selectable completion menu and preview candidate 0.
        let original_buf = self.buf.clone();
        let original_cursor = self.cursor;
        let first_rep = res.candidates[0].replacement.clone();
        self.buf
            .replace_range(res.replace_start..res.replace_end, &first_rep);
        self.cursor = res.replace_start + first_rep.len();
        self.history_browse = None;
        self.menu = Some(CompletionMenu {
            original_buf,
            original_cursor,
            replace_start: res.replace_start,
            replace_len: first_rep.len(),
            quote: res.quote,
            candidates: res.candidates,
            selected: 0,
        });
    }

    fn handle_menu_key(
        &mut self,
        shell: &Shell,
        key: &Key,
        out_fd: i32,
        term_size: (u16, u16),
    ) -> Option<StepResult> {
        match key {
            Key::Tab | Key::Right | Key::Down => {
                if let Some(menu) = self.menu.as_mut() {
                    menu.selected = (menu.selected + 1) % menu.candidates.len();
                    let rep = menu.candidates[menu.selected].replacement.clone();
                    let start = menu.replace_start;
                    let end = start + menu.replace_len;
                    self.buf.replace_range(start..end, &rep);
                    menu.replace_len = rep.len();
                    self.cursor = start + rep.len();
                }
                Some(StepResult::Continue)
            }
            Key::BackTab | Key::Left | Key::Up => {
                if let Some(menu) = self.menu.as_mut() {
                    menu.selected = if menu.selected == 0 {
                        menu.candidates.len() - 1
                    } else {
                        menu.selected - 1
                    };
                    let rep = menu.candidates[menu.selected].replacement.clone();
                    let start = menu.replace_start;
                    let end = start + menu.replace_len;
                    self.buf.replace_range(start..end, &rep);
                    menu.replace_len = rep.len();
                    self.cursor = start + rep.len();
                }
                Some(StepResult::Continue)
            }
            Key::Enter => {
                if let Some(menu) = self.menu.take() {
                    let cand = &menu.candidates[menu.selected];
                    let next_is_ws = self.buf[self.cursor..]
                        .chars()
                        .next()
                        .is_some_and(char::is_whitespace);
                    if cand.append_space && menu.quote == QuoteMode::None && !next_is_ws {
                        self.insert_str(" ");
                    }
                }
                Some(StepResult::Continue)
            }
            Key::Escape | Key::Ctrl('g') => {
                if let Some(menu) = self.menu.take() {
                    self.buf = menu.original_buf;
                    self.cursor = menu.original_cursor;
                }
                Some(StepResult::Continue)
            }
            Key::Ctrl('c') => Some(self.cancel_line(shell, out_fd, term_size)),
            _ => {
                // Close menu keeping currently selected text and fall through.
                self.menu = None;
                None
            }
        }
    }

    fn autosuggestion<'a>(&self, shell: &'a Shell) -> Option<&'a str> {
        if self.menu.is_some()
            || self.rsearch.is_some()
            || self.cursor != self.buf.len()
            || self.buf.is_empty()
            || self.buf.contains('\n')
        {
            return None;
        }
        shell.history.suggest(&self.buf)
    }

    fn adjust_cursor_row_for_resize(&mut self, new_cols: u16) {
        let new_cols = (new_cols as usize).max(1);
        if self.prev_cols as usize != new_cols {
            let (recomputed_row, _) = layout_position(
                self.ps1.last_line_width,
                self.ps2.last_line_width,
                &self.buf,
                self.cursor,
                new_cols,
            );
            self.prev_cursor_row = recomputed_row;
            self.prev_cols = new_cols as u16;
        }
    }

    fn render(&mut self, shell: &Shell, out_fd: i32, term_size: (u16, u16)) {
        self.render_inner(shell, out_fd, term_size, true);
    }

    fn render_inner(
        &mut self,
        shell: &Shell,
        out_fd: i32,
        term_size: (u16, u16),
        show_extras: bool,
    ) {
        let cols = (term_size.1 as usize).max(1);
        self.prev_cols = cols as u16;

        let mut frame = String::with_capacity(self.buf.len() + 256);
        // Hide cursor while updating.
        frame.push_str("\x1b[?25l\r");
        if self.prev_cursor_row > 0 {
            frame.push_str(&format!("\x1b[{}A", self.prev_cursor_row));
        }
        // Clear from editable origin to end of screen.
        frame.push_str("\x1b[J");

        let (end_row, target_row, target_col) = if let Some(rs) = &self.rsearch {
            self.render_rsearch_frame(shell, rs, cols, &mut frame)
        } else {
            self.render_normal_frame(shell, cols, show_extras, &mut frame)
        };

        // Reposition physical cursor from end_row to (target_row, target_col).
        frame.push('\r');
        if end_row > target_row {
            frame.push_str(&format!("\x1b[{}A", end_row - target_row));
        }
        if target_col > 0 {
            frame.push_str(&format!("\x1b[{target_col}C"));
        }
        frame.push_str("\x1b[?25h");

        let _ = os::write_all(out_fd, frame.as_bytes());
        self.prev_cursor_row = target_row;
    }

    fn render_rsearch_frame(
        &self,
        shell: &Shell,
        rs: &ReverseSearch,
        cols: usize,
        frame: &mut String,
    ) -> (usize, usize, usize) {
        let matched = rs.current_entry(shell);
        let label = if matched.is_some() || rs.query.is_empty() {
            format!("(reverse-i-search)'{}': ", rs.query)
        } else {
            format!("(failed reverse-i-search)'{}': ", rs.query)
        };
        let label_w = str_width(&label);
        frame.push_str("\x1b[36m");
        frame.push_str(&label);
        frame.push_str("\x1b[0m");

        let preview = matched.unwrap_or("").replace('\n', " \\n ");
        frame.push_str(&preview);

        let total_w = label_w + str_width(&preview);
        let end_row = if total_w == 0 {
            0
        } else {
            (total_w - 1) / cols
        };
        // Place cursor right after query inside quotes (or end of label).
        let target_row = label_w / cols;
        let target_col = label_w % cols;
        (end_row, target_row, target_col)
    }

    fn render_normal_frame(
        &self,
        shell: &Shell,
        cols: usize,
        show_extras: bool,
        frame: &mut String,
    ) -> (usize, usize, usize) {
        let highlighted = highlight::highlight(shell, &self.buf);
        let mut row = 0usize;
        let mut col = 0usize;

        // Emit first prompt line and advance column/row.
        frame.push_str(&self.ps1.last_line);
        advance_width(&mut row, &mut col, self.ps1.last_line_width, cols);

        // Emit highlighted buffer, replacing `\n` with `\r\n` + PS2 and
        // tracking exact visual columns.
        let mut chars = highlighted.chars().peekable();
        while let Some(ch) = chars.next() {
            if ch == '\x1b' {
                frame.push(ch);
                if chars.peek() == Some(&'[') {
                    frame.push('[');
                    chars.next();
                    for c in chars.by_ref() {
                        frame.push(c);
                        if ('\x40'..='\x7e').contains(&c) {
                            break;
                        }
                    }
                }
                continue;
            }
            if ch == '\n' {
                frame.push_str("\x1b[0m\r\n");
                row += 1;
                col = 0;
                frame.push_str(&self.ps2.last_line);
                advance_width(&mut row, &mut col, self.ps2.last_line_width, cols);
                continue;
            }
            if ch == '\t' {
                let spaces = 4 - (col % 4);
                for _ in 0..spaces {
                    frame.push(' ');
                    advance_char(&mut row, &mut col, 1, cols, frame);
                }
                continue;
            }
            let w = char_width(ch);
            if w == 2 && col + 2 > cols && col > 0 {
                frame.push_str("\r\n");
                row += 1;
                col = 0;
            }
            frame.push(ch);
            advance_char(&mut row, &mut col, w, cols, frame);
        }

        // Dim inline autosuggestion.
        if show_extras && let Some(sug) = self.autosuggestion(shell) {
            frame.push_str("\x1b[2;37m");
            for ch in sug.chars() {
                let w = char_width(ch);
                if w == 2 && col + 2 > cols && col > 0 {
                    frame.push_str("\r\n");
                    row += 1;
                    col = 0;
                }
                frame.push(ch);
                advance_char(&mut row, &mut col, w, cols, frame);
            }
            frame.push_str("\x1b[0m");
        }

        // Selectable completion menu below the input buffer.
        if show_extras && let Some(menu) = &self.menu {
            let menu_rows = render_completion_menu(menu, cols, frame);
            row += menu_rows;
        }

        let (target_row, target_col) = layout_position(
            self.ps1.last_line_width,
            self.ps2.last_line_width,
            &self.buf,
            self.cursor,
            cols,
        );

        (row, target_row, target_col)
    }
}

fn advance_width(row: &mut usize, col: &mut usize, width: usize, cols: usize) {
    let total = *col + width;
    *row += total / cols;
    *col = total % cols;
}

fn advance_char(row: &mut usize, col: &mut usize, w: usize, cols: usize, frame: &mut String) {
    *col += w;
    if *col >= cols {
        // Resolve VT100 deferred-wrap unambiguously by moving to next row col 0.
        frame.push_str("\r\n");
        *row += 1;
        *col = 0;
    }
}

/// Compute visual `(row, col)` of byte offset `target_offset` in `buf` given
/// terminal width `cols`.
pub(crate) fn layout_position(
    ps1_width: usize,
    ps2_width: usize,
    buf: &str,
    target_offset: usize,
    cols: usize,
) -> (usize, usize) {
    let cols = cols.max(1);
    let mut row = ps1_width / cols;
    let mut col = ps1_width % cols;
    let end = target_offset.min(buf.len());

    for ch in buf[..end].chars() {
        if ch == '\n' {
            row += 1;
            row += ps2_width / cols;
            col = ps2_width % cols;
            continue;
        }
        if ch == '\t' {
            let spaces = 4 - (col % 4);
            for _ in 0..spaces {
                col += 1;
                if col >= cols {
                    row += 1;
                    col = 0;
                }
            }
            continue;
        }
        let w = char_width(ch);
        if w == 2 && col + 2 > cols && col > 0 {
            row += 1;
            col = 0;
        }
        col += w;
        if col >= cols {
            row += 1;
            col = 0;
        }
    }

    (row, col)
}

fn render_completion_menu(menu: &CompletionMenu, cols: usize, frame: &mut String) -> usize {
    let max_item_w = menu
        .candidates
        .iter()
        .map(|c| str_width(&c.display))
        .max()
        .unwrap_or(1)
        .min(cols.saturating_sub(2).max(1));
    let cell_w = (max_item_w + 2).max(4);
    let num_cols = (cols / cell_w).max(1);
    let total_rows = menu.candidates.len().div_ceil(num_cols);
    let shown_rows = total_rows.min(MAX_MENU_ROWS);

    // Keep the selected row visible inside the bounded window.
    let sel_row = menu.selected / num_cols;
    let start_row = if sel_row >= shown_rows {
        sel_row + 1 - shown_rows
    } else {
        0
    };
    let end_row = (start_row + shown_rows).min(total_rows);

    let mut emitted_rows = 0usize;
    for r in start_row..end_row {
        frame.push_str("\r\n");
        emitted_rows += 1;
        for c in 0..num_cols {
            let idx = r * num_cols + c;
            let Some(cand) = menu.candidates.get(idx) else {
                break;
            };
            let label = truncate_to_width(&cand.display, cell_w.saturating_sub(2).max(1));
            let label_w = str_width(&label);
            if idx == menu.selected {
                frame.push_str("\x1b[7m");
                frame.push_str(&label);
                frame.push_str("\x1b[0m");
            } else {
                frame.push_str(&label);
            }
            if c + 1 < num_cols && idx + 1 < menu.candidates.len() {
                let pad = cell_w.saturating_sub(label_w);
                for _ in 0..pad {
                    frame.push(' ');
                }
            }
        }
    }

    if end_row < total_rows {
        let remaining = menu.candidates.len().saturating_sub(end_row * num_cols);
        if remaining > 0 {
            frame.push_str(&format!("\r\n\x1b[2m... ({remaining} more)\x1b[0m"));
            emitted_rows += 1;
        }
    }

    emitted_rows
}

fn truncate_to_width(s: &str, max_w: usize) -> String {
    let mut out = String::new();
    let mut w = 0;
    for ch in s.chars() {
        let cw = char_width(ch);
        if w + cw > max_w {
            break;
        }
        out.push(ch);
        w += cw;
    }
    out
}

/// True if `source` needs additional continuation lines before parsing as a
/// complete command.
pub fn command_needs_more_lines(source: &str, aliases: &BTreeMap<String, String>) -> bool {
    if source.trim().is_empty() {
        return false;
    }
    if has_trailing_line_continuation(source) {
        return true;
    }
    let mut with_nl = String::with_capacity(source.len() + 1);
    with_nl.push_str(source);
    with_nl.push('\n');
    parse::is_incomplete(&with_nl, aliases)
}

fn has_trailing_line_continuation(source: &str) -> bool {
    // Track quote and unquoted comment state across `source` so a trailing `\`
    // inside single quotes or a `#` comment is not mistaken for a line
    // continuation.
    let mut in_single = false;
    let mut in_double = false;
    let mut in_comment = false;
    let mut escaped = false;
    let mut at_word_start = true;
    for ch in source.chars() {
        if in_comment {
            if ch == '\n' {
                in_comment = false;
                at_word_start = true;
            }
            continue;
        }
        if escaped {
            escaped = false;
            if ch != '\n' {
                at_word_start = false;
            }
            continue;
        }
        if in_single {
            if ch == '\'' {
                in_single = false;
            }
            at_word_start = false;
            continue;
        }
        if in_double {
            match ch {
                '\\' => escaped = true,
                '"' => in_double = false,
                _ => {}
            }
            at_word_start = false;
            continue;
        }
        match ch {
            '\\' => escaped = true,
            '\'' => {
                in_single = true;
                at_word_start = false;
            }
            '"' => {
                in_double = true;
                at_word_start = false;
            }
            '#' if at_word_start => {
                in_comment = true;
                at_word_start = false;
            }
            ' ' | '\t' | '\n' | '\r' | ';' | '&' | '|' | '(' | ')' | '<' | '>' => {
                at_word_start = true;
            }
            _ => {
                at_word_start = false;
            }
        }
    }
    escaped
}

/// Read one complete command from a non-TTY input descriptor (pipe or file),
/// supporting multiline continuation cleanly without raw mode.
pub(crate) fn read_non_tty_command(in_fd: i32, out_fd: i32, shell: &mut Shell) -> ReadOutcome {
    let mut accumulated = String::new();
    let mut first_line = true;

    loop {
        if shell.interactive() {
            let ps_spec = if first_line {
                shell
                    .vars
                    .value("PS1")
                    .map(ToOwned::to_owned)
                    .unwrap_or_else(|| "$ ".into())
            } else {
                shell
                    .vars
                    .value("PS2")
                    .map(ToOwned::to_owned)
                    .unwrap_or_else(|| prompt::default_ps2().to_owned())
            };
            if let Ok(rendered) = prompt::format_prompt(shell, &ps_spec) {
                let _ = os::write_all(out_fd, rendered.as_bytes());
            }
        }

        let line = match read_raw_line(in_fd) {
            RawLine::Line(line) => line,
            RawLine::Signal(sig) => return ReadOutcome::Signal(sig),
            RawLine::Eof => {
                if accumulated.is_empty() {
                    return ReadOutcome::Eof;
                }
                return ReadOutcome::Line(accumulated);
            }
        };

        if !first_line {
            accumulated.push('\n');
        }
        accumulated.push_str(&line);
        first_line = false;

        if !command_needs_more_lines(&accumulated, &shell.aliases) {
            return ReadOutcome::Line(accumulated);
        }
    }
}

enum RawLine {
    Line(String),
    Signal(i32),
    Eof,
}

fn read_raw_line(fd: i32) -> RawLine {
    let mut bytes = Vec::new();
    let mut b = [0u8; 1];
    loop {
        match os::read(fd, &mut b) {
            Ok(0) => {
                if bytes.is_empty() {
                    return RawLine::Eof;
                }
                break;
            }
            Ok(_) => {
                if b[0] == b'\n' {
                    break;
                }
                bytes.push(b[0]);
            }
            Err(Errno::EINTR) => {
                if let Some(sig) = signal::take()
                    && sig != signal::SIGWINCH
                {
                    return RawLine::Signal(sig);
                }
                continue;
            }
            Err(_) => {
                if bytes.is_empty() {
                    return RawLine::Eof;
                }
                break;
            }
        }
    }
    if bytes.last() == Some(&b'\r') {
        bytes.pop();
    }
    RawLine::Line(String::from_utf8_lossy(&bytes).into_owned())
}

// --- UTF-8 grapheme and word boundary helpers ---

fn prev_char(s: &str, idx: usize) -> usize {
    if idx == 0 {
        return 0;
    }
    let mut i = idx - 1;
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

fn next_char(s: &str, idx: usize) -> usize {
    if idx >= s.len() {
        return s.len();
    }
    let len = s[idx..].chars().next().map_or(1, char::len_utf8);
    (idx + len).min(s.len())
}

fn is_combining_mark(c: char) -> bool {
    !c.is_control() && char_width(c) == 0
}

pub(crate) fn prev_grapheme(s: &str, idx: usize) -> usize {
    if idx == 0 {
        return 0;
    }
    let mut i = prev_char(s, idx);
    while i > 0 {
        let ch = s[i..].chars().next().unwrap_or(' ');
        if !is_combining_mark(ch) {
            break;
        }
        i = prev_char(s, i);
    }
    i
}

pub(crate) fn next_grapheme(s: &str, idx: usize) -> usize {
    if idx >= s.len() {
        return s.len();
    }
    let mut i = next_char(s, idx);
    while i < s.len() {
        let ch = s[i..].chars().next().unwrap_or(' ');
        if !is_combining_mark(ch) {
            break;
        }
        i = next_char(s, i);
    }
    i
}

pub(crate) fn prev_word(s: &str, idx: usize) -> usize {
    let mut i = idx;
    while i > 0 {
        let p = prev_grapheme(s, i);
        let ch = s[p..].chars().next().unwrap_or(' ');
        if ch.is_alphanumeric() {
            break;
        }
        i = p;
    }
    while i > 0 {
        let p = prev_grapheme(s, i);
        let ch = s[p..].chars().next().unwrap_or(' ');
        if !ch.is_alphanumeric() {
            break;
        }
        i = p;
    }
    i
}

pub(crate) fn next_word(s: &str, idx: usize) -> usize {
    let mut i = idx;
    while i < s.len() {
        let ch = s[i..].chars().next().unwrap_or(' ');
        if ch.is_alphanumeric() {
            break;
        }
        i = next_grapheme(s, i);
    }
    while i < s.len() {
        let ch = s[i..].chars().next().unwrap_or(' ');
        if !ch.is_alphanumeric() {
            break;
        }
        i = next_grapheme(s, i);
    }
    i
}
