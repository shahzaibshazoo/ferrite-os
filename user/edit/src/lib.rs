//! Ferrite OS terminal text editor library.
//!
//! Provides a reusable line-by-line syntax tokenizer ([`syntax`]), a B-tree rope
//! text buffer with grouped undo and redo ([`buffer`]), literal and regular
//! expression search ([`search`]), terminal input parsing ([`input`]), a
//! differential synchronized-output renderer ([`screen`]), atomic file storage
//! and crash recovery ([`storage`]), the multi-tab editor engine ([`editor`])
//! and the terminal session runner ([`app`]).

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

pub mod app;
pub mod buffer;
pub mod editor;
pub mod input;
pub mod screen;
pub mod search;
pub mod storage;
pub mod syntax;
