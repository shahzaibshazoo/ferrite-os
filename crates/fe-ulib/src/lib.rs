//! The standard library of Ferrite programs.
//!
//! `fe-ulib` follows the names and behaviour of Rust's `std` closely and has two
//! back ends behind one interface. On Ferrite (`target_os = "none"`) it talks to
//! the kernel with system calls and provides the runtime: program entry, panic
//! handler and memory allocator. On the laptop it uses the Linux underneath, so
//! the same program can be developed and tested with `cargo run`.
//!
//! ```ignore
//! #![no_std]
//! #![cfg_attr(not(test), no_main)]
//! use fe_ulib::prelude::*;
//!
//! fe_ulib::entry!(main);
//!
//! fn main() -> i32 {
//!     println!("hello");
//!     0
//! }
//! ```
//!
//! The program is `no_std` on the laptop too. That way it sees the same names on
//! both, and what would not build for Ferrite does not build on the laptop.
//! See [`entry!`] for the details.
//!
//! Errors are [`Errno`] everywhere. [`io::Error`] and [`io::Result`] are aliases.
#![no_std]

pub extern crate alloc;
#[cfg(not(target_os = "none"))]
extern crate std;

/// The contract with the kernel: shared structs and constants.
pub use fe_abi as abi;
pub use fe_abi::{Errno, Result};

#[cfg_attr(target_os = "none", path = "sys/ferrite.rs")]
#[cfg_attr(not(target_os = "none"), path = "sys/host.rs")]
mod back;

#[cfg(any(target_os = "none", test))]
mod dirent;
mod exit;

pub mod display;
pub mod env;
pub mod fs;
pub mod heap;
pub mod io;
pub mod net;
pub mod path;
pub mod poll;
pub mod prelude;
pub mod process;
pub mod rand;
pub mod rt;
pub mod shm;
pub mod signal;
pub mod sync;
#[path = "system.rs"]
pub mod sys;
pub mod term;
pub mod thread;
pub mod time;

/// The collections of the `alloc` crate, for example `BTreeMap` and `VecDeque`.
pub mod collections {
    pub use alloc::collections::*;
}
