//! The server side of the SSH 2 protocol without any input or output of its own.
//!
//! Bytes from the socket go in, bytes for the socket come out, and everything
//! the application has to decide or do is reported as an [`Event`]. See the
//! README for the list of algorithms and limits.
//!
//! ```
//! use fe_ssh::{AuthMethod, Config, Event, HostKey, Program, Server};
//!
//! # fn random(out: &mut [u8]) { out.fill(7) }
//! let host_key = HostKey::generate(&mut random);
//! let mut server = Server::new(Config::default(), random, host_key);
//!
//! // One turn of the loop around a socket.
//! # let received: &[u8] = b"";
//! let alive = server.input(received).is_ok();
//! while let Some(event) = server.poll_event() {
//!     match event {
//!         Event::Auth(request) => match request.method {
//!             AuthMethod::Password(password) if password.expose() == b"..." => {
//!                 let _ = server.accept_auth();
//!             }
//!             _ => {
//!                 let _ = server.reject_auth();
//!             }
//!         },
//!         Event::Start { channel, program: Program::Exec(command), .. } => {
//!             // Start the command, then tell the client that it runs.
//!             let _ = server.accept_request(channel);
//!         }
//!         Event::Data { channel, data } => {
//!             // Write `data` to the program, then allow the client to send more.
//!             let _ = server.consumed(channel, data.len());
//!         }
//!         _ => {}
//!     }
//! }
//! let to_write = server.take_output();
//! # assert!(alive && to_write.starts_with(b"SSH-2.0-"));
//! ```
#![no_std]
#![forbid(unsafe_code)]
#![warn(missing_docs)]

extern crate alloc;

mod auth;
mod authorized;
mod base64;
mod channel;
mod cipher;
mod error;
mod event;
mod kex;
mod key;
mod msg;
mod random;
mod server;
mod wire;

#[cfg(test)]
mod tests;

/// Compiles the example of the README.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct Readme;

pub use authorized::{AuthorizedKey, AuthorizedKeys, Restrictions};
pub use error::Error;
pub use event::{
    AuthMethod, AuthRequest, ChannelId, Event, Program, PtyRequest, Secret, WindowSize,
};
pub use key::{HostKey, KeyError, PublicKey};
pub use random::Random;
pub use server::{Algorithms, Config, Server};
