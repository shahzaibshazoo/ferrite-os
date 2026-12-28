//! Calendar, time zones, configuration, arguments, patterns and text helpers.
//!
//! Plain code that most Ferrite programs share. It needs only `alloc`, has no
//! dependencies, never touches the system and never panics on bad input.
#![no_std]
#![forbid(unsafe_code)]
#![warn(missing_docs)]

extern crate alloc;

#[cfg(test)]
extern crate std;

pub mod args;
pub mod config;
pub mod datetime;
pub mod glob;
pub mod json;
pub mod regex;
pub mod text;
pub mod tz;
mod tz_table;

/// Compiles and runs the example of the README with the tests.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct Readme;
