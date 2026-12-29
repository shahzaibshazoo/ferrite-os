#![cfg_attr(target_os = "none", no_std)]
#![forbid(unsafe_code)]

extern crate alloc;

pub mod app;
pub mod blocks;
pub mod cache;
pub mod config;
pub mod mines;
pub mod rng;
pub mod snake;

pub use app::GamesApp;
pub use config::GameKind;
pub use config::GamesConfig;
