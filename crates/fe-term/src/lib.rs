//! The model behind a terminal window, compatible with `xterm-256color`.
//!
//! [`Terminal`] takes the output of a program and keeps the screen, the
//! scrollback, the modes and everything else a window needs to draw. It also
//! turns keys, the mouse and pasted text into the bytes a program expects. It
//! draws nothing and does no input or output itself.
//!
//! ```
//! use fe_term::{Key, Mods, Terminal};
//!
//! let mut term = Terminal::new(24, 80);
//! term.feed(b"\x1b[1;32mready\x1b[0m\r\n\x1b[6n");
//! assert_eq!(term.view_row(0).text(), "ready");
//! assert_eq!(term.take_replies(), b"\x1b[2;1R");
//! assert_eq!(term.encode_key(Key::Up, Mods::NONE, ""), b"\x1b[A");
//! ```
#![no_std]
#![forbid(unsafe_code)]
#![warn(missing_docs)]

extern crate alloc;

mod cell;
mod dispatch;
mod history;
mod input;
mod links;
mod osc;
mod palette;
mod parser;
mod resize;
mod screen;
mod select;
mod terminal;
mod view;
mod width;
mod width_table;

pub use cell::{Attrs, Cell, Color, Row, Style, Underline};
pub use input::{Key, Mods, MouseButton, MouseEvent, MouseKind};
pub use palette::{Palette, Rgb};
pub use select::{Match, Point, SelectMode};
pub use terminal::{Config, CursorShape, Event, MAX_COLS, MAX_ROWS, Modes, MouseMode, Terminal};
pub use view::CursorView;
pub use width::char_width;
