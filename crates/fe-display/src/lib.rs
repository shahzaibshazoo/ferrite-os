//! Protocol between the compositor and its clients, and keyboard layouts.
//!
//! The compositor listens on the local socket `display`. A client talks to it
//! with [`Request`] messages and hears back with [`Event`] messages. Pixels do
//! not go through the socket: the client draws into shared memory and says
//! which part changed.
//!
//! * [`Connection`] and [`WindowBuffer`] are the client side.
//! * [`Listener`], [`ClientConn`] and [`ClientBuffer`] are the server side.
//! * [`keyboard`] turns key codes into text and handles shortcuts.
//!
//! All positions and sizes on the wire are screen pixels. The interface scale
//! is in [`Appearance::scale_percent`]: a client that lays out in logical
//! pixels multiplies before it sends and divides what it receives.
//!
//! # A client
//!
//! ```no_run
//! use fe_display::{Connection, Event, WindowBuffer, WindowKind, WindowSpec};
//!
//! # fn main() -> fe_ulib::Result<()> {
//! let mut conn = Connection::connect("org.ferrite.hello")?;
//! let window = conn.create_window(WindowSpec::new(WindowKind::Normal, 320, 200, "Hello"))?;
//! let mut buffer = WindowBuffer::new(window);
//! while let Some(event) = conn.next_event(None)? {
//!     buffer.handle_event(&event);
//!     match event {
//!         Event::Configure { width, height, .. } => buffer.resize(width, height)?,
//!         Event::CloseRequested { .. } => break,
//!         _ => {}
//!     }
//!     if let Some(frame) = buffer.frame()?
//!         && frame.fresh
//!     {
//!         frame.pixels.fill(0xFF17_1B21);
//!         buffer.commit(&mut conn, &[])?;
//!     }
//! }
//! # Ok(())
//! # }
//! ```
//!
//! # Framing
//!
//! Every message is a 12 byte little endian header followed by the payload:
//! payload length (`u32`), message type (`u16`), zero (`u16`), window id
//! (`u32`, 0 when the message is about no window). Request types start at 1,
//! event types at `0x8001`. Decoding is strict: unknown types, over long
//! payloads, strings or lists, bad UTF-8, unknown values and left over bytes
//! are all `EPROTO`.
#![no_std]

/// Compiles the examples of the README with the tests.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct Readme;

mod buffer;
mod client;
mod event;
pub mod keyboard;
mod request;
mod server;
mod types;
mod wire;

pub use buffer::{Frame, WindowBuffer};
pub use client::{CONNECT_TIMEOUT, Connection, SEND_TIMEOUT, socket_name};
pub use event::{Event, Welcome};
pub use request::{Input, Request};
pub use server::{
    ClientBuffer, ClientConn, Listener, MAX_QUEUED_BYTES, MAX_QUEUED_MESSAGES, STALL_LIMIT,
};
pub use types::*;
pub use wire::HEADER_LEN;

/// The rectangle of damage lists and regions.
pub use fe_ulib::abi::sys::Rect;

/// The version a client states in [`Request::Hello`]. A server refuses others.
pub const PROTOCOL_VERSION: u32 = 1;

/// The name of the compositor's socket.
pub const SOCKET_NAME: &str = "display";

/// Longest application id, in bytes.
pub const MAX_APP_ID: usize = 128;
/// Longest window or notification title, in bytes. Longer ones are cut.
pub const MAX_TITLE: usize = 512;
/// Longest icon name, in bytes.
pub const MAX_ICON: usize = 64;
/// Longest notification body, in bytes. Longer ones are cut.
pub const MAX_BODY: usize = 4096;
/// Largest clipboard text, in bytes.
pub const MAX_CLIPBOARD: usize = 1024 * 1024;
/// Longest text of one [`Input::Text`], in bytes.
pub const MAX_INJECT_TEXT: usize = 4096;
/// Longest text of one [`Event::Key`], in bytes.
pub const MAX_KEY_TEXT: usize = 64;
/// Longest theme, accent or keyboard layout name, in bytes.
pub const MAX_NAME: usize = 32;
/// Longest path, in bytes.
pub const MAX_PATH: usize = 4096;
/// Longest message of an [`Event::Error`], in bytes. Longer ones are cut.
pub const MAX_ERROR_TEXT: usize = 256;
/// Most rectangles in one damage list or region.
pub const MAX_RECTS: usize = 256;
/// Most windows in one [`Event::WindowList`].
pub const MAX_WINDOWS: usize = 256;
/// Largest width, height or stride of a window or buffer, in pixels.
pub const MAX_SIDE: u32 = 8192;
