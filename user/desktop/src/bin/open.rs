//! Ferrite `open` helper binary.
//!
//! Resolves a file or directory against user and system handler tables and
//! launches the associated application.

#![no_std]
#![cfg_attr(not(test), no_main)]
#![forbid(unsafe_code)]

extern crate alloc;

use alloc::string::String;
use alloc::vec::Vec;

use desktop::runtime::open_with_handler;
use fe_ulib::env;
use fe_ulib::prelude::*;
use fe_util::args::{ArgError, Command};

#[cfg(not(test))]
fe_ulib::entry!(main);

fn build_command() -> Command {
    Command::new("open")
        .about("Open a file or directory with its configured application")
        .option(None, "root", "DIR", "System root directory (default /)")
        .positional("file", "File or directory to open", 1, 1)
}

fn main() -> i32 {
    let raw_args: Vec<String> = env::args().skip(1).collect();
    let cmd = build_command();
    let parsed = match cmd.parse(&raw_args) {
        Ok(m) => m,
        Err(err) => {
            match &err {
                ArgError::Help(_) | ArgError::Version(_) => println!("{err}"),
                ArgError::Usage { .. } => eprintln!("{err}"),
            }
            return err.exit_code();
        }
    };

    let Some(target) = parsed.positional(0) else {
        eprintln!("open: missing file argument");
        return 2;
    };
    let root = parsed.value("root").unwrap_or("/");
    let home = env::var("HOME").ok();

    match open_with_handler(target, root, home.as_deref()) {
        Ok(_) => 0,
        Err(msg) => {
            eprintln!("open: {msg}");
            1
        }
    }
}
