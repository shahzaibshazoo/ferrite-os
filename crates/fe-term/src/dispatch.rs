//! What each control character and escape sequence does.

use crate::cell::{Attrs, Color, Underline};
use crate::parser::{Params, Perform};
use crate::terminal::{Charset, CursorShape, Event, MouseMode, Terminal};
use alloc::format;

/// Longest operating system command that is kept, unless it may be a clipboard.
const OSC_LIMIT: usize = 16 * 1024;
/// Room for about a megabyte of clipboard text in base64.
const OSC_LIMIT_CLIPBOARD: usize = 1400 * 1024;
/// Most titles remembered by CSI 22 t.
const TITLE_STACK: usize = 10;

impl Perform for Terminal {
    fn print(&mut self, c: char) {
        self.print_char(c);
    }

    fn print_ascii(&mut self, run: &[u8]) {
        self.print_run(run);
    }

    fn execute(&mut self, c: char) {
        match c {
            '\x07' => self.event(Event::Bell),
            '\x08' => self.backspace(),
            '\t' => self.tab(1),
            '\n' | '\x0b' | '\x0c' => {
                self.index();
                if self.modes.newline {
                    self.carriage_return();
                }
            }
            '\r' => self.carriage_return(),
            '\x0e' => self.charsets.active = 1,
            '\x0f' => self.charsets.active = 0,
            '\u{84}' => {
                self.index();
            }
            '\u{85}' => self.next_line(),
            '\u{88}' => self.set_tab_stop(),
            '\u{8d}' => self.reverse_index(),
            '\u{8e}' => self.charsets.single = Some(2),
            '\u{8f}' => self.charsets.single = Some(3),
            '\u{9a}' => self.primary_attributes(),
            _ => {}
        }
    }

    fn esc_dispatch(&mut self, intermediates: &[u8], byte: u8) {
        match (intermediates, byte) {
            ([], b'7') => self.save_cursor(),
            ([], b'8') => self.restore_cursor(),
            ([], b'=') => self.modes.app_keypad = true,
            ([], b'>') => self.modes.app_keypad = false,
            ([], b'D') => {
                self.index();
            }
            ([], b'E') => self.next_line(),
            ([], b'H') => self.set_tab_stop(),
            ([], b'M') => self.reverse_index(),
            ([], b'N') => self.charsets.single = Some(2),
            ([], b'O') => self.charsets.single = Some(3),
            ([], b'Z') => self.primary_attributes(),
            ([], b'c') => self.reset(),
            ([], b'n') => self.charsets.active = 2,
            ([], b'o') => self.charsets.active = 3,
            ([set @ (b'(' | b')' | b'*' | b'+')], _) => {
                let slot = usize::from(set - b'(');
                self.charsets.sets[slot] = match byte {
                    b'0' => Charset::Graphics,
                    b'A' => Charset::British,
                    _ => Charset::Ascii,
                };
            }
            ([b'#'], b'8') => self.alignment_test(),
            _ => {}
        }
    }

    fn csi_dispatch(&mut self, private: u8, p: &Params, intermediates: &[u8], byte: u8) {
        // Only the colour sequences have parts separated by colons.
        if p.has_subs() && !(private == 0 && intermediates.is_empty() && byte == b'm') {
            return;
        }
        match (private, intermediates) {
            (0, []) => self.csi_plain(p, byte),
            (b'?', []) => self.csi_dec(p, byte),
            (b'>', []) => match byte {
                b'c' if p.get(0) == 0 => self.reply(b"\x1b[>41;354;0c"),
                b'q' if p.get(0) == 0 => {
                    let name = concat!("\x1bP>|ferrite(", env!("CARGO_PKG_VERSION"), ")\x1b\\");
                    self.reply(name.as_bytes());
                }
                _ => {}
            },
            (b'=', []) => {
                if byte == b'c' && p.get(0) == 0 {
                    self.reply(b"\x1bP!|00000000\x1b\\");
                }
            }
            (0, [b'!']) if byte == b'p' => self.soft_reset(),
            (0, [b' ']) => match byte {
                b'q' => self.set_cursor_style(p.get(0)),
                // Scroll left and right.
                b'@' => self.shift_region(0, p.or(0, 1), false),
                b'A' => self.shift_region(0, p.or(0, 1), true),
                _ => {}
            },
            (0, [b'"']) if byte == b'q' => match p.get(0) {
                0 | 2 => self.pen.attrs.remove(Attrs::PROTECTED),
                1 => self.pen.attrs.insert(Attrs::PROTECTED),
                _ => {}
            },
            (0, [b'\'']) => {
                if (self.top..=self.bottom).contains(&self.cursor.row) {
                    match byte {
                        b'}' => self.shift_region(self.cursor.col, p.or(0, 1), true),
                        b'~' => self.shift_region(self.cursor.col, p.or(0, 1), false),
                        _ => {}
                    }
                }
            }
            (0, [b'$']) if byte == b'p' => {
                let mode = p.get(0);
                let state = match mode {
                    4 => report(self.modes.insert),
                    20 => report(self.modes.newline),
                    _ => 0,
                };
                self.reply(format!("\x1b[{mode};{state}$y").as_bytes());
            }
            (b'?', [b'$']) if byte == b'p' => {
                let mode = p.get(0);
                let state = self.dec_mode(mode).map_or(0, report);
                self.reply(format!("\x1b[?{mode};{state}$y").as_bytes());
            }
            _ => {}
        }
    }

    fn osc_dispatch(&mut self, data: &str, bell: bool) {
        self.osc(data, bell);
    }

    fn osc_limit(&self) -> usize {
        if self.config.allow_clipboard_write {
            OSC_LIMIT_CLIPBOARD
        } else {
            OSC_LIMIT
        }
    }
}

/// The value DECRQM answers for a mode that is set or not.
fn report(set: bool) -> u8 {
    if set { 1 } else { 2 }
}

impl Terminal {
    fn next_line(&mut self) {
        self.carriage_return();
        self.index();
    }

    fn set_tab_stop(&mut self) {
        self.tabs[self.cursor.col] = true;
    }

    fn primary_attributes(&mut self) {
        // A VT220 with ANSI colour.
        self.reply(b"\x1b[?62;22c");
    }

    fn set_cursor_style(&mut self, style: u16) {
        (self.cursor_shape, self.cursor_blink) = match style {
            0 => (self.config.cursor_shape, self.config.cursor_blink),
            1 | 2 => (CursorShape::Block, style == 1),
            3 | 4 => (CursorShape::Underline, style == 3),
            5 | 6 => (CursorShape::Bar, style == 5),
            _ => return,
        };
        self.damage.mark(self.cursor.row);
    }

    fn csi_plain(&mut self, p: &Params, byte: u8) {
        let n = p.or(0, 1);
        match byte {
            b'@' => self.insert_chars(n),
            b'A' => self.up(n),
            b'B' | b'e' => self.down(n),
            b'C' | b'a' => self.right(n),
            b'D' => self.left(n),
            b'E' => {
                self.down(n);
                self.carriage_return();
            }
            b'F' => {
                self.up(n);
                self.carriage_return();
            }
            b'G' | b'`' => self.set_col(n - 1),
            b'H' | b'f' => self.goto(n - 1, p.or(1, 1) - 1),
            b'I' => self.tab(n),
            b'J' => self.erase_display(p.get(0), false),
            b'K' => self.erase_line(p.get(0), false),
            b'L' => self.insert_lines(n),
            b'M' => self.delete_lines(n),
            b'P' => self.delete_chars(n),
            b'S' => self.scroll_up(self.top, self.bottom, n, true),
            // With more parameters this is mouse highlight tracking.
            b'T' | b'^' if p.len() <= 1 => self.scroll_down(self.top, self.bottom, n),
            b'X' => self.erase_chars(n),
            b'Z' => self.back_tab(n),
            b'b' => self.repeat(n),
            b'c' if p.get(0) == 0 => self.primary_attributes(),
            b'd' => self.set_row(n - 1),
            b'g' => match p.get(0) {
                0 => self.tabs[self.cursor.col] = false,
                3 => self.tabs.fill(false),
                _ => {}
            },
            b'h' | b'l' => {
                for i in 0..p.len() {
                    match p.get(i) {
                        4 => self.modes.insert = byte == b'h',
                        20 => self.modes.newline = byte == b'h',
                        _ => {}
                    }
                }
            }
            b'm' => self.sgr(p),
            b'n' => match p.get(0) {
                5 => self.reply(b"\x1b[0n"),
                6 => {
                    let (row, col) = self.reported_position();
                    self.reply(format!("\x1b[{row};{col}R").as_bytes());
                }
                _ => {}
            },
            b'r' => {
                let bottom = p.or(1, u16::MAX) - 1;
                self.set_margins(n - 1, bottom);
            }
            b's' if p.len() == 0 => self.save_cursor(),
            b'u' if p.len() == 0 => self.restore_cursor(),
            b't' => self.window_op(p),
            _ => {}
        }
    }

    /// The cursor as reports give it, counted from 1.
    fn reported_position(&self) -> (usize, usize) {
        let row = if self.modes.origin {
            self.cursor.row.saturating_sub(self.top)
        } else {
            self.cursor.row
        };
        (row + 1, self.cursor.col + 1)
    }

    fn window_op(&mut self, p: &Params) {
        let (w, h) = self.cell_pixels;
        let (w, h) = (usize::from(w), usize::from(h));
        let (rows, cols) = (self.rows, self.cols);
        // Requests to move or resize the window are ignored. So is the request
        // to report the title, which would let a file type commands.
        match p.get(0) {
            14 if w > 0 && h > 0 => {
                self.reply(format!("\x1b[4;{};{}t", rows * h, cols * w).as_bytes());
            }
            16 if w > 0 && h > 0 => self.reply(format!("\x1b[6;{h};{w}t").as_bytes()),
            18 => self.reply(format!("\x1b[8;{rows};{cols}t").as_bytes()),
            19 => self.reply(format!("\x1b[9;{rows};{cols}t").as_bytes()),
            22 if p.get(1) != 1 => {
                if self.title_stack.len() == TITLE_STACK {
                    self.title_stack.remove(0);
                }
                self.title_stack.push(self.title.clone());
            }
            23 if p.get(1) != 1 => {
                if let Some(title) = self.title_stack.pop() {
                    self.title = title.clone();
                    self.event(Event::Title(title));
                }
            }
            _ => {}
        }
    }

    fn csi_dec(&mut self, p: &Params, byte: u8) {
        match byte {
            b'h' | b'l' => {
                for i in 0..p.len() {
                    self.set_dec_mode(p.get(i), byte == b'h');
                }
            }
            b'J' => self.erase_display(p.get(0), true),
            b'K' => self.erase_line(p.get(0), true),
            b'W' if p.get(0) == 5 => {
                self.tabs = crate::terminal::default_tabs(0, self.cols);
            }
            b'n' if p.get(0) == 6 => {
                let (row, col) = self.reported_position();
                self.reply(format!("\x1b[?{row};{col};1R").as_bytes());
            }
            _ => {}
        }
    }

    /// Whether a private mode is set, `None` if it is not known.
    fn dec_mode(&self, mode: u16) -> Option<bool> {
        let m = &self.modes;
        Some(match mode {
            1 => m.app_cursor,
            5 => m.reverse_screen,
            6 => m.origin,
            7 => m.autowrap,
            8 => m.auto_repeat,
            9 => m.mouse == MouseMode::Press,
            12 => self.cursor_blink,
            25 => m.cursor_visible,
            45 => m.reverse_wrap,
            66 => m.app_keypad,
            47 | 1047 | 1049 => self.on_alt,
            1000 => m.mouse == MouseMode::PressRelease,
            1002 => m.mouse == MouseMode::Drag,
            1003 => m.mouse == MouseMode::Motion,
            1004 => m.focus_events,
            1006 => m.sgr_mouse,
            1007 => m.alternate_scroll,
            2004 => m.bracketed_paste,
            2026 => m.synchronized,
            _ => return None,
        })
    }

    fn set_dec_mode(&mut self, mode: u16, on: bool) {
        match mode {
            1 => self.modes.app_cursor = on,
            5 => {
                if self.modes.reverse_screen != on {
                    self.modes.reverse_screen = on;
                    self.damage.mark_all();
                }
            }
            6 => {
                self.modes.origin = on;
                self.goto(0, 0);
            }
            7 => {
                self.modes.autowrap = on;
                self.cursor.pending_wrap = false;
            }
            8 => self.modes.auto_repeat = on,
            9 => self.set_mouse(MouseMode::Press, on),
            12 => {
                self.cursor_blink = on;
                self.damage.mark(self.cursor.row);
            }
            25 => self.modes.cursor_visible = on,
            45 => self.modes.reverse_wrap = on,
            66 => self.modes.app_keypad = on,
            47 => self.switch_screen(on),
            1047 => {
                if !on && self.on_alt {
                    self.clear_screen();
                }
                self.switch_screen(on);
            }
            1048 => {
                if on {
                    self.save_cursor();
                } else {
                    self.restore_cursor();
                }
            }
            1049 => {
                if on {
                    self.save_cursor();
                    self.switch_screen(true);
                    self.clear_screen();
                } else {
                    // xterm restores the cursor even if it was not switched.
                    self.switch_screen(false);
                    self.restore_cursor();
                }
            }
            1000 => self.set_mouse(MouseMode::PressRelease, on),
            1002 => self.set_mouse(MouseMode::Drag, on),
            1003 => self.set_mouse(MouseMode::Motion, on),
            1004 => self.modes.focus_events = on,
            1006 => self.modes.sgr_mouse = on,
            1007 => self.modes.alternate_scroll = on,
            2004 => self.modes.bracketed_paste = on,
            2026 => self.modes.synchronized = on,
            _ => {}
        }
    }

    fn set_mouse(&mut self, mode: MouseMode, on: bool) {
        self.modes.mouse = if on { mode } else { MouseMode::Off };
        self.last_motion = None;
    }

    /// Select graphic rendition: colours and attributes.
    fn sgr(&mut self, p: &Params) {
        if p.len() == 0 {
            self.reset_pen();
            return;
        }
        let mut i = 0;
        while i < p.len() {
            // The parts after colons belong to this value.
            let mut end = i + 1;
            while p.is_sub(end) {
                end += 1;
            }
            let code = p.get(i);
            let subs = end - i - 1;
            match code {
                38 | 48 | 58 => {
                    let color = if subs > 0 {
                        colon_color(p, i + 1, subs)
                    } else {
                        let (color, used) = semicolon_color(p, i + 1);
                        end += used;
                        color
                    };
                    if let Some(color) = color {
                        match code {
                            38 => self.pen.fg = color,
                            48 => self.pen.bg = color,
                            _ => self.pen.underline_color = color,
                        }
                    }
                }
                4 => {
                    let kind = match (subs, p.get(i + 1)) {
                        (0, _) => Underline::Single,
                        (_, 0) => Underline::None,
                        (_, 2) => Underline::Double,
                        (_, 3) => Underline::Curly,
                        (_, 4) => Underline::Dotted,
                        (_, 5) => Underline::Dashed,
                        _ => Underline::Single,
                    };
                    self.pen.attrs.set_underline(kind);
                }
                _ => self.sgr_one(code),
            }
            i = end;
        }
    }

    fn reset_pen(&mut self) {
        // Hyperlinks and protection are not renditions.
        let protected = self.pen.attrs.contains(Attrs::PROTECTED);
        let link = self.pen.link;
        self.pen = Default::default();
        self.pen.link = link;
        if protected {
            self.pen.attrs.insert(Attrs::PROTECTED);
        }
    }

    fn sgr_one(&mut self, code: u16) {
        let attrs = &mut self.pen.attrs;
        match code {
            0 => self.reset_pen(),
            1 => attrs.insert(Attrs::BOLD),
            2 => attrs.insert(Attrs::DIM),
            3 => attrs.insert(Attrs::ITALIC),
            5 | 6 => attrs.insert(Attrs::BLINK),
            7 => attrs.insert(Attrs::INVERSE),
            8 => attrs.insert(Attrs::HIDDEN),
            9 => attrs.insert(Attrs::STRIKE),
            21 => attrs.set_underline(Underline::Double),
            22 => attrs.remove(Attrs::BOLD | Attrs::DIM),
            23 => attrs.remove(Attrs::ITALIC),
            24 => attrs.set_underline(Underline::None),
            25 => attrs.remove(Attrs::BLINK),
            27 => attrs.remove(Attrs::INVERSE),
            28 => attrs.remove(Attrs::HIDDEN),
            29 => attrs.remove(Attrs::STRIKE),
            30..=37 => self.pen.fg = Color::Indexed((code - 30) as u8),
            39 => self.pen.fg = Color::Default,
            40..=47 => self.pen.bg = Color::Indexed((code - 40) as u8),
            49 => self.pen.bg = Color::Default,
            59 => self.pen.underline_color = Color::Default,
            90..=97 => self.pen.fg = Color::Indexed((code - 90 + 8) as u8),
            100..=107 => self.pen.bg = Color::Indexed((code - 100 + 8) as u8),
            _ => {}
        }
    }
}

fn byte(v: u16) -> u8 {
    v.min(255) as u8
}

/// A colour written as `38:5:n` or `38:2::r:g:b`. `at` is the first part after
/// the 38 and `n` the number of parts.
fn colon_color(p: &Params, at: usize, n: usize) -> Option<Color> {
    match p.get(at) {
        5 if n >= 2 => Some(Color::Indexed(byte(p.get(at + 1)))),
        2 if n >= 4 => {
            // With five parts or more the second one names a colour space.
            let rgb = if n >= 5 { at + 2 } else { at + 1 };
            Some(Color::Rgb(
                byte(p.get(rgb)),
                byte(p.get(rgb + 1)),
                byte(p.get(rgb + 2)),
            ))
        }
        _ => None,
    }
}

/// A colour written as `38;5;n` or `38;2;r;g;b`. Returns the colour and how
/// many parameters it took.
fn semicolon_color(p: &Params, at: usize) -> (Option<Color>, usize) {
    let left = p.len().saturating_sub(at);
    match p.get(at) {
        5 if left >= 2 => (Some(Color::Indexed(byte(p.get(at + 1)))), 2),
        2 if left >= 4 => (
            Some(Color::Rgb(
                byte(p.get(at + 1)),
                byte(p.get(at + 2)),
                byte(p.get(at + 3)),
            )),
            4,
        ),
        // Cut short: nothing after it can be read with certainty.
        _ => (None, left),
    }
}
