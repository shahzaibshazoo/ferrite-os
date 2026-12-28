//! What nearly every program wants in scope: `use fe_ulib::prelude::*;`.
//!
//! Put this line in every module of a program. The program itself is
//! `#![no_std]`, see [`entry!`](crate::entry).

pub use alloc::borrow::ToOwned;
pub use alloc::boxed::Box;
pub use alloc::rc::Rc;
pub use alloc::string::{String, ToString};
pub use alloc::sync::Arc;
pub use alloc::vec::Vec;
pub use alloc::{format, vec};
pub use core::time::Duration;

pub use crate::io::{BufRead, Read, Seek, Write};
pub use crate::{eprint, eprintln, print, println};
