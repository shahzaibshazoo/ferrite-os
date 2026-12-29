//! Streaming parser for terminal key, mouse, paste and OSC 52 clipboard input.

use alloc::string::String;
use alloc::vec::Vec;
use fe_util::text::encode::base64_decode;

/// Modifier keys held during a key or mouse event.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Modifiers {
    /// Shift modifier.
    pub shift: bool,
    /// Alt or Meta modifier.
    pub alt: bool,
    /// Control modifier.
    pub ctrl: bool,
}

impl Modifiers {
    /// No modifiers pressed.
    pub const NONE: Self = Self {
        shift: false,
        alt: false,
        ctrl: false,
    };
    /// Shift only.
    pub const SHIFT: Self = Self {
        shift: true,
        alt: false,
        ctrl: false,
    };
    /// Alt only.
    pub const ALT: Self = Self {
        shift: false,
        alt: true,
        ctrl: false,
    };
    /// Ctrl only.
    pub const CTRL: Self = Self {
        shift: false,
        alt: false,
        ctrl: true,
    };

    fn from_xterm_param(param: u32) -> Self {
        let bits = param.saturating_sub(1);
        Self {
            shift: bits & 1 != 0,
            alt: bits & 2 != 0 || bits & 8 != 0,
            ctrl: bits & 4 != 0,
        }
    }
}

/// Logical key pressed on the terminal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyCode {
    /// Printable or control-modified character.
    Char(char),
    /// Enter or Return.
    Enter,
    /// Tab key.
    Tab,
    /// Backspace key.
    Backspace,
    /// Escape key.
    Escape,
    /// Up arrow.
    Up,
    /// Down arrow.
    Down,
    /// Left arrow.
    Left,
    /// Right arrow.
    Right,
    /// Home key.
    Home,
    /// End key.
    End,
    /// Page up.
    PageUp,
    /// Page down.
    PageDown,
    /// Insert key.
    Insert,
    /// Forward delete.
    Delete,
    /// Function key F1..F12.
    F(u8),
}

/// A parsed keyboard event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeyEvent {
    /// Key code.
    pub code: KeyCode,
    /// Active modifiers.
    pub mods: Modifiers,
}

impl KeyEvent {
    /// Construct a key event.
    pub const fn new(code: KeyCode, mods: Modifiers) -> Self {
        Self { code, mods }
    }
}

/// Mouse action decoded from SGR or X10 terminal mouse reports.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseAction {
    /// Left button pressed.
    LeftDown,
    /// Left button dragged while held.
    LeftDrag,
    /// Button released.
    Release,
    /// Middle button pressed.
    MiddleDown,
    /// Right button pressed.
    RightDown,
    /// Mouse wheel scrolled up.
    WheelUp,
    /// Mouse wheel scrolled down.
    WheelDown,
}

/// A parsed mouse event with 0-based terminal coordinates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MouseEvent {
    /// Mouse action.
    pub action: MouseAction,
    /// 0-based screen row.
    pub row: usize,
    /// 0-based screen column.
    pub col: usize,
    /// Modifiers held during the mouse action.
    pub mods: Modifiers,
}

/// High-level terminal input events.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InputEvent {
    /// Keyboard press.
    Key(KeyEvent),
    /// Mouse click, drag, release or wheel scroll.
    Mouse(MouseEvent),
    /// Bracketed paste payload (`\x1b[200~` ... `\x1b[201~`).
    Paste(String),
    /// Clipboard text received via an OSC 52 reply.
    Clipboard(String),
}

/// Incremental byte-stream parser that handles split escape and UTF-8 sequences.
#[derive(Default, Debug)]
pub struct InputParser {
    buf: Vec<u8>,
    in_paste: bool,
    paste_buf: Vec<u8>,
}

const PASTE_START: &[u8] = b"\x1b[200~";
const PASTE_END: &[u8] = b"\x1b[201~";
/// Maximum buffered bracketed-paste payload (4 MiB) to guard against
/// unbounded memory growth when a paste closing sequence never arrives.
pub const MAX_PASTE_BYTES: usize = 4 * 1024 * 1024;

impl InputParser {
    /// Create a fresh input parser.
    pub fn new() -> Self {
        Self::default()
    }

    /// True if bytes are buffered waiting for either more input or an escape timeout.
    pub fn has_pending(&self) -> bool {
        !self.buf.is_empty()
    }

    /// Append raw bytes from the terminal and emit all complete events.
    pub fn feed(&mut self, bytes: &[u8], out: &mut Vec<InputEvent>) {
        self.buf.extend_from_slice(bytes);
        self.parse_available(false, out);
    }

    /// Flush a lone trailing `0x1B` as [`KeyCode::Escape`] after the escape
    /// disambiguation timeout expires.
    pub fn flush_escape(&mut self, out: &mut Vec<InputEvent>) {
        self.parse_available(true, out);
    }

    fn parse_available(&mut self, flush_esc: bool, out: &mut Vec<InputEvent>) {
        loop {
            if self.in_paste {
                if let Some(pos) = find_subslice(&self.buf, PASTE_END) {
                    let room = MAX_PASTE_BYTES.saturating_sub(self.paste_buf.len());
                    let take = pos.min(room);
                    self.paste_buf.extend_from_slice(&self.buf[..take]);
                    self.buf.drain(..pos + PASTE_END.len());
                    let raw = core::mem::take(&mut self.paste_buf);
                    self.in_paste = false;
                    let text = decode_paste_text(&raw);
                    out.push(InputEvent::Paste(text));
                    continue;
                }
                // Keep up to PASTE_END.len() - 1 trailing bytes in case the
                // closing sequence is split across reads.
                let keep = PASTE_END.len() - 1;
                if self.buf.len() > keep {
                    let avail = self.buf.len() - keep;
                    let room = MAX_PASTE_BYTES.saturating_sub(self.paste_buf.len());
                    let take = avail.min(room);
                    self.paste_buf.extend_from_slice(&self.buf[..take]);
                    self.buf.drain(..avail);
                    if self.paste_buf.len() >= MAX_PASTE_BYTES {
                        let raw = core::mem::take(&mut self.paste_buf);
                        self.in_paste = false;
                        let text = decode_paste_text(&raw);
                        out.push(InputEvent::Paste(text));
                        continue;
                    }
                }
                break;
            }

            if self.buf.is_empty() {
                break;
            }

            let b0 = self.buf[0];
            if b0 == 0x1B {
                if self.buf.len() == 1 {
                    if flush_esc {
                        self.buf.remove(0);
                        out.push(InputEvent::Key(KeyEvent::new(
                            KeyCode::Escape,
                            Modifiers::NONE,
                        )));
                        continue;
                    }
                    break;
                }
                match self.parse_escape(flush_esc, out) {
                    ParseStep::Consumed => continue,
                    ParseStep::NeedMore => {
                        if flush_esc {
                            self.buf.remove(0);
                            out.push(InputEvent::Key(KeyEvent::new(
                                KeyCode::Escape,
                                Modifiers::NONE,
                            )));
                            continue;
                        }
                        break;
                    }
                }
            }

            if b0 < 0x20 || b0 == 0x7F {
                self.buf.remove(0);
                out.push(InputEvent::Key(decode_control_byte(b0)));
                continue;
            }

            // UTF-8 character.
            let needed = utf8_char_len(b0);
            if self.buf.len() < needed {
                if flush_esc {
                    // Drop malformed trailing byte.
                    self.buf.remove(0);
                    continue;
                }
                break;
            }
            match core::str::from_utf8(&self.buf[..needed]) {
                Ok(s) => {
                    if let Some(ch) = s.chars().next() {
                        out.push(InputEvent::Key(KeyEvent::new(
                            KeyCode::Char(ch),
                            Modifiers::NONE,
                        )));
                    }
                    self.buf.drain(..needed);
                }
                Err(_) => {
                    self.buf.remove(0);
                }
            }
        }
    }

    fn parse_escape(&mut self, flush_esc: bool, out: &mut Vec<InputEvent>) -> ParseStep {
        let b1 = self.buf[1];
        match b1 {
            b'[' => self.parse_csi(out),
            b'O' => self.parse_ss3(out),
            b']' => self.parse_osc(out),
            0x1B => {
                // Double escape, e.g. Alt + CSI sequence in some terminals.
                if self.buf.len() == 2 {
                    if flush_esc {
                        self.buf.remove(0);
                        out.push(InputEvent::Key(KeyEvent::new(
                            KeyCode::Escape,
                            Modifiers::NONE,
                        )));
                        return ParseStep::Consumed;
                    }
                    return ParseStep::NeedMore;
                }
                if self.buf[2] == b'[' {
                    self.buf.remove(0);
                    let before = out.len();
                    let step = self.parse_csi(out);
                    if matches!(step, ParseStep::Consumed) {
                        for ev in &mut out[before..] {
                            if let InputEvent::Key(k) = ev {
                                k.mods.alt = true;
                            }
                        }
                    } else {
                        // Restore leading ESC so next feed sees the whole sequence.
                        self.buf.insert(0, 0x1B);
                    }
                    step
                } else {
                    self.buf.remove(0);
                    out.push(InputEvent::Key(KeyEvent::new(
                        KeyCode::Escape,
                        Modifiers::NONE,
                    )));
                    ParseStep::Consumed
                }
            }
            _ => {
                // Alt + single byte / UTF-8 char.
                if b1 < 0x20 || b1 == 0x7F {
                    self.buf.drain(..2);
                    let mut key = decode_control_byte(b1);
                    key.mods.alt = true;
                    out.push(InputEvent::Key(key));
                    ParseStep::Consumed
                } else {
                    let needed = utf8_char_len(b1);
                    if self.buf.len() < 1 + needed {
                        return ParseStep::NeedMore;
                    }
                    if let Ok(s) = core::str::from_utf8(&self.buf[1..1 + needed])
                        && let Some(ch) = s.chars().next()
                    {
                        out.push(InputEvent::Key(KeyEvent::new(
                            KeyCode::Char(ch),
                            Modifiers::ALT,
                        )));
                    }
                    self.buf.drain(..1 + needed);
                    ParseStep::Consumed
                }
            }
        }
    }

    fn parse_ss3(&mut self, out: &mut Vec<InputEvent>) -> ParseStep {
        if self.buf.len() < 3 {
            return ParseStep::NeedMore;
        }
        let code = self.buf[2];
        self.buf.drain(..3);
        let key = match code {
            b'A' => Some(KeyCode::Up),
            b'B' => Some(KeyCode::Down),
            b'C' => Some(KeyCode::Right),
            b'D' => Some(KeyCode::Left),
            b'H' => Some(KeyCode::Home),
            b'F' => Some(KeyCode::End),
            b'P' => Some(KeyCode::F(1)),
            b'Q' => Some(KeyCode::F(2)),
            b'R' => Some(KeyCode::F(3)),
            b'S' => Some(KeyCode::F(4)),
            b'M' => Some(KeyCode::Enter),
            _ => None,
        };
        if let Some(k) = key {
            out.push(InputEvent::Key(KeyEvent::new(k, Modifiers::NONE)));
        }
        ParseStep::Consumed
    }

    fn parse_osc(&mut self, out: &mut Vec<InputEvent>) -> ParseStep {
        // Look for BEL (0x07) or ST (\x1b\\).
        let mut i = 2usize;
        let mut end = None;
        let mut term_len = 0usize;
        while i < self.buf.len() {
            if self.buf[i] == 0x07 {
                end = Some(i);
                term_len = 1;
                break;
            }
            if self.buf[i] == 0x1B && self.buf.get(i + 1) == Some(&b'\\') {
                end = Some(i);
                term_len = 2;
                break;
            }
            i += 1;
        }
        let Some(body_end) = end else {
            // Bound malformed/unterminated OSC sequences.
            if self.buf.len() > 1024 * 1024 {
                self.buf.clear();
                return ParseStep::Consumed;
            }
            return ParseStep::NeedMore;
        };
        let payload = self.buf[2..body_end].to_vec();
        self.buf.drain(..body_end + term_len);
        if let Ok(text) = core::str::from_utf8(&payload)
            && let Some(rest) = text.strip_prefix("52;")
            && let Some((_, b64)) = rest.split_once(';')
            && b64 != "?"
            && let Ok(decoded) = base64_decode(b64)
            && let Ok(clip) = String::from_utf8(decoded)
        {
            out.push(InputEvent::Clipboard(clip));
        }
        ParseStep::Consumed
    }

    fn parse_csi(&mut self, out: &mut Vec<InputEvent>) -> ParseStep {
        if self.buf.starts_with(PASTE_START) {
            self.buf.drain(..PASTE_START.len());
            self.in_paste = true;
            self.paste_buf.clear();
            return ParseStep::Consumed;
        }
        if PASTE_START.starts_with(&self.buf) {
            return ParseStep::NeedMore;
        }

        // Legacy X10 mouse: ESC [ M Cb Cx Cy
        if self.buf.len() >= 3 && self.buf[2] == b'M' {
            if self.buf.len() < 6 {
                return ParseStep::NeedMore;
            }
            let cb = self.buf[3].saturating_sub(32);
            let cx = self.buf[4].saturating_sub(33) as usize;
            let cy = self.buf[5].saturating_sub(33) as usize;
            self.buf.drain(..6);
            if let Some(ev) = decode_mouse(cb, cx, cy, false) {
                out.push(InputEvent::Mouse(ev));
            }
            return ParseStep::Consumed;
        }

        // Scan for CSI final byte (0x40..=0x7E).
        let mut i = 2usize;
        while i < self.buf.len() {
            let b = self.buf[i];
            if (0x40..=0x7E).contains(&b) {
                let params = self.buf[2..i].to_vec();
                let final_byte = b;
                self.buf.drain(..=i);
                decode_csi(&params, final_byte, out);
                return ParseStep::Consumed;
            }
            if i > 64 {
                self.buf.drain(..=i);
                return ParseStep::Consumed;
            }
            i += 1;
        }
        ParseStep::NeedMore
    }
}

enum ParseStep {
    Consumed,
    NeedMore,
}

fn decode_control_byte(b: u8) -> KeyEvent {
    match b {
        0x00 => KeyEvent::new(KeyCode::Char(' '), Modifiers::CTRL),
        0x08 => KeyEvent::new(KeyCode::Backspace, Modifiers::CTRL),
        0x09 => KeyEvent::new(KeyCode::Tab, Modifiers::NONE),
        0x0A | 0x0D => KeyEvent::new(KeyCode::Enter, Modifiers::NONE),
        0x1B => KeyEvent::new(KeyCode::Escape, Modifiers::NONE),
        0x1F => KeyEvent::new(KeyCode::Char('/'), Modifiers::CTRL),
        0x7F => KeyEvent::new(KeyCode::Backspace, Modifiers::NONE),
        1..=26 => {
            let ch = char::from(b'a' + (b - 1));
            KeyEvent::new(KeyCode::Char(ch), Modifiers::CTRL)
        }
        _ => KeyEvent::new(KeyCode::Char(char::from(b)), Modifiers::CTRL),
    }
}

fn decode_csi(params: &[u8], final_byte: u8, out: &mut Vec<InputEvent>) {
    // SGR mouse: ESC [ < Cb ; Cx ; Cy M/m
    if let Some(rest) = params.strip_prefix(b"<")
        && matches!(final_byte, b'M' | b'm')
    {
        if let Ok(s) = core::str::from_utf8(rest) {
            let mut parts = s.split(';');
            if let (Some(cb), Some(cx), Some(cy)) = (
                parts.next().and_then(|v| v.parse::<u8>().ok()),
                parts.next().and_then(|v| v.parse::<usize>().ok()),
                parts.next().and_then(|v| v.parse::<usize>().ok()),
            ) && let Some(ev) = decode_mouse(
                cb,
                cx.saturating_sub(1),
                cy.saturating_sub(1),
                final_byte == b'm',
            ) {
                out.push(InputEvent::Mouse(ev));
            }
        }
        return;
    }

    let text = core::str::from_utf8(params).unwrap_or("");
    let nums: Vec<u32> = if text.is_empty() {
        Vec::new()
    } else {
        text.split(';')
            .map(|p| p.parse::<u32>().unwrap_or(0))
            .collect()
    };

    // CSI u (kitty / fixterms): ESC [ codepoint ; modifiers u
    if final_byte == b'u' {
        let cp = nums.first().copied().unwrap_or(0);
        let mods = nums
            .get(1)
            .copied()
            .map(Modifiers::from_xterm_param)
            .unwrap_or_default();
        if let Some(ch) = char::from_u32(cp) {
            let code = match ch {
                '\r' | '\n' => KeyCode::Enter,
                '\t' => KeyCode::Tab,
                '\x1b' => KeyCode::Escape,
                '\x7f' => KeyCode::Backspace,
                c => KeyCode::Char(c),
            };
            out.push(InputEvent::Key(KeyEvent::new(code, mods)));
        }
        return;
    }

    // modifyOtherKeys: ESC [ 27 ; mod ; code ~
    if final_byte == b'~' && nums.first() == Some(&27) && nums.len() >= 3 {
        let mods = Modifiers::from_xterm_param(nums[1]);
        if let Some(ch) = char::from_u32(nums[2]) {
            out.push(InputEvent::Key(KeyEvent::new(KeyCode::Char(ch), mods)));
        }
        return;
    }

    let mods = if nums.len() >= 2 {
        Modifiers::from_xterm_param(nums[1])
    } else {
        Modifiers::NONE
    };

    let key = match final_byte {
        b'A' => Some((KeyCode::Up, mods)),
        b'B' => Some((KeyCode::Down, mods)),
        b'C' => Some((KeyCode::Right, mods)),
        b'D' => Some((KeyCode::Left, mods)),
        b'H' => Some((KeyCode::Home, mods)),
        b'F' => Some((KeyCode::End, mods)),
        b'Z' => Some((KeyCode::Tab, Modifiers::SHIFT)),
        b'P' => Some((KeyCode::F(1), mods)),
        b'Q' => Some((KeyCode::F(2), mods)),
        b'R' => Some((KeyCode::F(3), mods)),
        b'S' => Some((KeyCode::F(4), mods)),
        b'~' => match nums.first().copied().unwrap_or(0) {
            1 | 7 => Some((KeyCode::Home, mods)),
            2 => Some((KeyCode::Insert, mods)),
            3 => Some((KeyCode::Delete, mods)),
            4 | 8 => Some((KeyCode::End, mods)),
            5 => Some((KeyCode::PageUp, mods)),
            6 => Some((KeyCode::PageDown, mods)),
            11 => Some((KeyCode::F(1), mods)),
            12 => Some((KeyCode::F(2), mods)),
            13 => Some((KeyCode::F(3), mods)),
            14 => Some((KeyCode::F(4), mods)),
            15 => Some((KeyCode::F(5), mods)),
            17 => Some((KeyCode::F(6), mods)),
            18 => Some((KeyCode::F(7), mods)),
            19 => Some((KeyCode::F(8), mods)),
            20 => Some((KeyCode::F(9), mods)),
            21 => Some((KeyCode::F(10), mods)),
            23 => Some((KeyCode::F(11), mods)),
            24 => Some((KeyCode::F(12), mods)),
            _ => None,
        },
        _ => None,
    };
    if let Some((code, m)) = key {
        out.push(InputEvent::Key(KeyEvent::new(code, m)));
    }
}

fn decode_mouse(cb: u8, col: usize, row: usize, sgr_release: bool) -> Option<MouseEvent> {
    let mods = Modifiers {
        shift: cb & 4 != 0,
        alt: cb & 8 != 0,
        ctrl: cb & 16 != 0,
    };
    let motion = cb & 32 != 0;
    let wheel = cb & 64 != 0;
    let btn = cb & 3;
    let action = if wheel {
        match btn {
            0 => MouseAction::WheelUp,
            1 => MouseAction::WheelDown,
            _ => return None,
        }
    } else if sgr_release || (!motion && btn == 3) {
        MouseAction::Release
    } else if motion {
        if btn == 0 {
            MouseAction::LeftDrag
        } else {
            return None;
        }
    } else {
        match btn {
            0 => MouseAction::LeftDown,
            1 => MouseAction::MiddleDown,
            2 => MouseAction::RightDown,
            _ => return None,
        }
    };
    Some(MouseEvent {
        action,
        row,
        col,
        mods,
    })
}

fn decode_paste_text(raw: &[u8]) -> String {
    let s = String::from_utf8_lossy(raw);
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\r' {
            if chars.peek() == Some(&'\n') {
                chars.next();
            }
            out.push('\n');
        } else {
            out.push(c);
        }
    }
    out
}

fn find_subslice(hay: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > hay.len() {
        return None;
    }
    hay.windows(needle.len()).position(|w| w == needle)
}

fn utf8_char_len(first: u8) -> usize {
    if first < 0x80 {
        1
    } else if first & 0xE0 == 0xC0 {
        2
    } else if first & 0xF0 == 0xE0 {
        3
    } else if first & 0xF8 == 0xF0 {
        4
    } else {
        1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_split_csi_and_alt_arrows() {
        let mut p = InputParser::new();
        let mut ev = Vec::new();
        p.feed(b"\x1b[1;", &mut ev);
        assert!(ev.is_empty());
        p.feed(b"3A", &mut ev);
        assert_eq!(
            ev,
            [InputEvent::Key(KeyEvent::new(KeyCode::Up, Modifiers::ALT))]
        );
    }

    #[test]
    fn parses_bracketed_paste_and_normalizes_cr() {
        let mut p = InputParser::new();
        let mut ev = Vec::new();
        p.feed(b"\x1b[200~hello\rworld\r\n!\x1b[20", &mut ev);
        assert!(ev.is_empty());
        p.feed(b"1~", &mut ev);
        assert_eq!(ev, [InputEvent::Paste(String::from("hello\nworld\n!"))]);
    }

    #[test]
    fn parses_sgr_mouse_and_ctrl_slash() {
        let mut p = InputParser::new();
        let mut ev = Vec::new();
        p.feed(b"\x1b[<0;12;5M\x1b[<0;12;5m\x1b[<64;1;1M\x1f", &mut ev);
        assert_eq!(ev.len(), 4);
        assert_eq!(
            ev[0],
            InputEvent::Mouse(MouseEvent {
                action: MouseAction::LeftDown,
                row: 4,
                col: 11,
                mods: Modifiers::NONE,
            })
        );
        assert_eq!(
            ev[1],
            InputEvent::Mouse(MouseEvent {
                action: MouseAction::Release,
                row: 4,
                col: 11,
                mods: Modifiers::NONE,
            })
        );
        assert_eq!(
            ev[2],
            InputEvent::Mouse(MouseEvent {
                action: MouseAction::WheelUp,
                row: 0,
                col: 0,
                mods: Modifiers::NONE,
            })
        );
        assert_eq!(
            ev[3],
            InputEvent::Key(KeyEvent::new(KeyCode::Char('/'), Modifiers::CTRL))
        );
    }

    #[test]
    fn parses_osc52_clipboard() {
        let mut p = InputParser::new();
        let mut ev = Vec::new();
        p.feed(b"\x1b]52;c;aGVsbG8=\x07", &mut ev);
        assert_eq!(ev, [InputEvent::Clipboard(String::from("hello"))]);
    }
}
