//! Pure-Rust RFB (VNC) remote desktop server for Ferrite OS.
//!
//! `remoted` connects to the `fe-display` compositor using `Capture` and
//! `Inject`, listens exclusively on loopback `127.0.0.1` (default port 5900),
//! verifies that every connecting loopback peer belongs to root or the session
//! owner, and serves up to four simultaneous RFB 3.3 / 3.7 / 3.8 viewers.
#![no_std]
#![forbid(unsafe_code)]
#![warn(missing_docs)]

extern crate alloc;

pub mod auth;
pub mod config;
pub mod encode;
pub mod keysym;
pub mod pixel;
pub mod rfb;
pub mod server;
pub mod zlib;

use fe_display::CONNECT_TIMEOUT;
use fe_ulib::env;
use fe_ulib::prelude::*;

use crate::auth::SystemPeerAuthorizer;
use crate::config::{ConfigError, load_config};
use crate::server::RemotedServer;

/// Entry logic invoked by the `remoted` daemon binary.
pub fn run_cli() -> i32 {
    let args: Vec<String> = env::args().skip(1).collect();
    let cfg = match load_config(&args) {
        Ok(cfg) => cfg,
        Err(ConfigError::Cli { text, exit_code }) => {
            if exit_code == 0 {
                println!("{text}");
            } else {
                eprintln!("{text}");
            }
            return exit_code;
        }
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };

    let mut srv = match RemotedServer::start(cfg, Box::new(SystemPeerAuthorizer), CONNECT_TIMEOUT) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };

    if let Err(e) = srv.run_until_signal() {
        eprintln!("{e}");
        return 1;
    }
    0
}
